pub mod drm;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::Utc;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::webview::{Cookie, PageLoadEvent};
use tauri::{Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::auth::{self, AccountSecrets, AccountType, CookieRecord, CredentialStore};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const DIRECT_HTTP_USER_AGENT: &str = "Lectra/0.1.0 (+https://github.com/AkinciGorkem/lectra)";

const SYNC_BRIDGE_WINDOW_PREFIX: &str = "sync-bridge-";
const WEBVIEW_FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const WEBVIEW_LOAD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_SYNC_PAGES: usize = 50;
const COURSE_FIELDS: &str = "id,title,visible_instructors,image_480x270,estimated_content_length,avg_rating_recent,completion_ratio,course_is_drmed";
const LECTURE_FIELDS: &str = "id,title,object_index,asset,supplementary_assets,is_drmed";
const ASSET_FIELDS: &str =
    "asset_type,time_estimation,is_drmed,media_license_token,media_sources,stream_urls";
const CHAPTER_FIELDS: &str = "id,title,object_index";
const QUIZ_FIELDS: &str = "id,title,object_index";
const LECTURE_TITLE_FTS_SOURCE: &str = "lecture_title";

pub fn portal_base_url(portal_subdomain: &str) -> AppResult<String> {
    let portal = auth::validate_portal_subdomain(portal_subdomain)?;
    Ok(format!("https://{portal}.udemy.com"))
}

pub fn subscribed_courses_url(portal_subdomain: &str) -> AppResult<String> {
    let base = portal_base_url(portal_subdomain)?;
    Ok(format!(
        "{base}/api-2.0/users/me/subscribed-courses?page_size=100&fields[course]={COURSE_FIELDS}"
    ))
}

pub fn subscription_course_enrollments_url(portal_subdomain: &str) -> AppResult<String> {
    let base = portal_base_url(portal_subdomain)?;
    Ok(format!(
        "{base}/api-2.0/users/me/subscription-course-enrollments?page_size=100&fields[course]={COURSE_FIELDS}"
    ))
}

pub fn curriculum_items_url(portal_subdomain: &str, course_id: i64) -> AppResult<String> {
    if course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {course_id}"
        )));
    }
    let base = portal_base_url(portal_subdomain)?;
    Ok(format!(
        "{base}/api-2.0/courses/{course_id}/cached-subscriber-curriculum-items?page_size=200&fields[lecture]={LECTURE_FIELDS}&fields[asset]={ASSET_FIELDS}&fields[chapter]={CHAPTER_FIELDS}&fields[quiz]={QUIZ_FIELDS}"
    ))
}

/// Builds the direct Rust HTTP client for background media/attachment transfers.
///
/// Primary Udemy JSON sync traffic runs through WebView2 so requests carry Chromium/Edge's
/// native TLS fingerprint and `cf_clearance` session; direct Rust downloads intentionally use
/// a clean non-browser client User-Agent rather than spoofing a browser or mobile client.
pub fn build_direct_http_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(DIRECT_HTTP_USER_AGENT)
        .cookie_store(true)
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|err| AppError::Download(format!("failed to build direct HTTP client: {err}")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncProgress {
    pub account_id: String,
    pub stage: String,
    pub courses_synced: usize,
    pub total_courses: usize,
    pub lectures_synced: usize,
    pub current_course_title: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebviewFetchResponse {
    pub request_id: String,
    pub status: u16,
    pub body: String,
}

#[derive(Default)]
pub struct PendingWebviewFetches {
    pending: Mutex<HashMap<String, oneshot::Sender<WebviewFetchResponse>>>,
}

impl fmt::Debug for PendingWebviewFetches {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("PendingWebviewFetches")
            .field("pending_count", &count)
            .finish()
    }
}

impl PendingWebviewFetches {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, request_id: String) -> oneshot::Receiver<WebviewFetchResponse> {
        let (tx, rx) = oneshot::channel();
        let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        guard.insert(request_id, tx);
        rx
    }

    pub fn complete(&self, response: WebviewFetchResponse) -> bool {
        let sender = {
            let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            guard.remove(&response.request_id)
        };
        match sender {
            Some(tx) => tx.send(response).is_ok(),
            None => false,
        }
    }

    pub fn remove(&self, request_id: &str) {
        let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(request_id);
    }

    pub fn clear(&self) {
        let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
    }
}

struct PendingFetchGuard<'a> {
    registry: &'a PendingWebviewFetches,
    request_id: String,
}

impl Drop for PendingFetchGuard<'_> {
    fn drop(&mut self) {
        self.registry.remove(&self.request_id);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedCourse {
    pub id: i64,
    pub title: String,
    pub instructor_name: Option<String>,
    pub thumbnail_url: Option<String>,
    pub total_duration_sec: i64,
    pub avg_rating: f64,
    pub completion_ratio: f64,
    pub is_drm_flagged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LectureAssetType {
    Video,
    Article,
    Quiz,
    CodingExercise,
}

impl LectureAssetType {
    pub const fn as_db_str(&self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Article => "Article",
            Self::Quiz => "Quiz",
            Self::CodingExercise => "CodingExercise",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSection {
    pub id: i64,
    pub object_index: i64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLecture {
    pub id: i64,
    pub section_id: i64,
    pub object_index: i64,
    pub title: String,
    pub asset_type: LectureAssetType,
    pub duration_sec: i64,
    pub is_drm_protected: bool,
    pub stream_url_cache: Option<String>,
    pub attachments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ParsedCurriculum {
    pub sections: Vec<ParsedSection>,
    pub lectures: Vec<ParsedLecture>,
}

fn looks_like_html_or_challenge(body: &str) -> bool {
    let trimmed = body.trim_start();
    if trimmed.starts_with('<') {
        return true;
    }
    let lowered = trimmed.to_ascii_lowercase();
    lowered.contains("<!doctype html")
        || lowered.contains("cf-challenge")
        || lowered.contains("just a moment")
}

fn validate_and_extract_results(
    status: u16,
    body: &str,
) -> AppResult<(Vec<Value>, Option<String>)> {
    if matches!(status, 401 | 403 | 429) {
        return Err(AppError::SessionOrCloudflareChallenge(format!(
            "Udemy API rejected request with HTTP {status}"
        )));
    }

    if looks_like_html_or_challenge(body) {
        return Err(AppError::SessionOrCloudflareChallenge(format!(
            "Udemy API returned HTML/Cloudflare interstitial (HTTP {status})"
        )));
    }

    if !(200..300).contains(&status) {
        return Err(AppError::SessionOrCloudflareChallenge(format!(
            "unexpected HTTP {status} response from Udemy API"
        )));
    }

    let parsed: Value = serde_json::from_str(body).map_err(|err| {
        AppError::SessionOrCloudflareChallenge(format!(
            "Udemy API returned non-JSON payload (HTTP {status}): {err}"
        ))
    })?;

    let Some(obj) = parsed.as_object() else {
        return Err(AppError::SessionOrCloudflareChallenge(
            "Udemy API response JSON root is not an object".to_string(),
        ));
    };

    let Some(results) = obj.get("results").and_then(Value::as_array) else {
        return Err(AppError::SessionOrCloudflareChallenge(
            "Udemy API response missing required 'results' array".to_string(),
        ));
    };

    let next_url = obj
        .get("next")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok((results.clone(), next_url))
}

fn parse_instructor_names(course_obj: &serde_json::Map<String, Value>) -> Option<String> {
    let instructors = course_obj
        .get("visible_instructors")
        .and_then(Value::as_array)?;
    let names: Vec<&str> = instructors
        .iter()
        .filter_map(|entry| {
            entry
                .get("display_name")
                .and_then(Value::as_str)
                .or_else(|| entry.get("title").and_then(Value::as_str))
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

fn parse_course_item(item: &Value) -> Option<ParsedCourse> {
    let course_obj = item
        .get("course")
        .and_then(Value::as_object)
        .or_else(|| item.as_object())?;

    let id = course_obj.get("id").and_then(Value::as_i64)?;
    let title = course_obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())?
        .to_string();

    let instructor_name = parse_instructor_names(course_obj);
    let thumbnail_url = course_obj
        .get("image_480x270")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let estimated_minutes = course_obj
        .get("estimated_content_length")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let total_duration_sec = estimated_minutes.saturating_mul(60);

    let avg_rating = course_obj
        .get("avg_rating_recent")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let completion_ratio = course_obj
        .get("completion_ratio")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let is_drm_flagged = drm::detect_course_drm(item);

    Some(ParsedCourse {
        id,
        title,
        instructor_name,
        thumbnail_url,
        total_duration_sec,
        avg_rating,
        completion_ratio,
        is_drm_flagged,
    })
}

fn parse_courses_page(status: u16, body: &str) -> AppResult<(Vec<ParsedCourse>, Option<String>)> {
    let (results, next_url) = validate_and_extract_results(status, body)?;
    let courses = results.iter().filter_map(parse_course_item).collect();
    Ok((courses, next_url))
}

pub fn parse_courses_payload(status: u16, body: &str) -> AppResult<Vec<ParsedCourse>> {
    let (courses, _) = parse_courses_page(status, body)?;
    Ok(courses)
}

fn classify_lecture_asset_type(
    item_class: &str,
    item_obj: &serde_json::Map<String, Value>,
) -> LectureAssetType {
    match item_class {
        "quiz" => {
            if item_obj
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("coding-problem"))
            {
                LectureAssetType::CodingExercise
            } else {
                LectureAssetType::Quiz
            }
        }
        "practice" => LectureAssetType::CodingExercise,
        _ => {
            let asset_type = item_obj
                .get("asset")
                .and_then(Value::as_object)
                .and_then(|asset| asset.get("asset_type"))
                .and_then(Value::as_str)
                .unwrap_or_default();

            if asset_type.eq_ignore_ascii_case("video")
                || asset_type.eq_ignore_ascii_case("videomashup")
            {
                LectureAssetType::Video
            } else if asset_type.eq_ignore_ascii_case("quiz") {
                LectureAssetType::Quiz
            } else if asset_type.eq_ignore_ascii_case("codingexercise")
                || asset_type.eq_ignore_ascii_case("practice")
            {
                LectureAssetType::CodingExercise
            } else {
                LectureAssetType::Article
            }
        }
    }
}

fn parse_curriculum_page(
    status: u16,
    body: &str,
    mut current_section_id: Option<i64>,
    course_is_drm_flagged: bool,
) -> AppResult<(ParsedCurriculum, Option<i64>, Option<String>)> {
    let (results, next_url) = validate_and_extract_results(status, body)?;
    let mut curriculum = ParsedCurriculum::default();

    for item in &results {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(item_class) = obj.get("_class").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let object_index = obj.get("object_index").and_then(Value::as_i64).unwrap_or(0);
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Untitled")
            .to_string();

        match item_class {
            "chapter" => {
                current_section_id = Some(id);
                curriculum.sections.push(ParsedSection {
                    id,
                    object_index,
                    title,
                });
            }
            "lecture" | "quiz" | "practice" => {
                let section_id = match current_section_id {
                    Some(existing) => existing,
                    None => {
                        let fallback_id = -id.abs().max(1);
                        current_section_id = Some(fallback_id);
                        curriculum.sections.push(ParsedSection {
                            id: fallback_id,
                            object_index: 0,
                            title: "General".to_string(),
                        });
                        fallback_id
                    }
                };

                let asset_type = classify_lecture_asset_type(item_class, obj);
                let duration_sec = obj
                    .get("asset")
                    .and_then(Value::as_object)
                    .and_then(|asset| asset.get("time_estimation"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .max(0);

                let is_drm_protected = drm::detect_lecture_drm(item, course_is_drm_flagged);
                let stream_url_cache = drm::extract_non_drm_stream_url(item, is_drm_protected);

                let attachments_json =
                    match obj.get("supplementary_assets").and_then(Value::as_array) {
                        Some(assets) => serde_json::to_string(assets)?,
                        None => "[]".to_string(),
                    };

                curriculum.lectures.push(ParsedLecture {
                    id,
                    section_id,
                    object_index,
                    title,
                    asset_type,
                    duration_sec,
                    is_drm_protected,
                    stream_url_cache,
                    attachments_json,
                });
            }
            _ => {}
        }
    }

    Ok((curriculum, current_section_id, next_url))
}

pub fn parse_curriculum_payload(
    status: u16,
    body: &str,
    course_is_drm_flagged: bool,
) -> AppResult<ParsedCurriculum> {
    let (curriculum, _, _) = parse_curriculum_page(status, body, None, course_is_drm_flagged)?;
    Ok(curriculum)
}

fn has_valid_session_cookie(secrets: &AccountSecrets) -> bool {
    secrets.cookies.iter().any(|cookie| {
        (cookie.name.eq_ignore_ascii_case("access_token")
            || cookie.name.eq_ignore_ascii_case("dj_session_id"))
            && !cookie.value.trim().is_empty()
    })
}

fn validate_same_portal_url(raw_url: &str, portal_subdomain: &str) -> AppResult<Url> {
    let portal = auth::validate_portal_subdomain(portal_subdomain)?;
    let expected_host = format!("{portal}.udemy.com");
    let origin = Url::parse(&format!("https://{expected_host}/"))
        .map_err(|err| AppError::InvalidInput(format!("invalid portal origin URL: {err}")))?;
    let parsed = if raw_url.starts_with('/') {
        origin.join(raw_url)
    } else {
        Url::parse(raw_url)
    }
    .map_err(|err| AppError::InvalidInput(format!("invalid Udemy API URL: {err}")))?;

    if parsed.scheme() != "https" || parsed.host_str() != Some(expected_host.as_str()) {
        return Err(AppError::InvalidInput(format!(
            "API URL host must match https://{expected_host}"
        )));
    }
    Ok(parsed)
}

fn sync_bridge_window_label(account_id: &str) -> String {
    let sanitized: String = account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{SYNC_BRIDGE_WINDOW_PREFIX}{sanitized}")
}

fn seed_webview_cookies(window: &WebviewWindow, cookies: &[CookieRecord], portal_subdomain: &str) {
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

        if let Err(err) = window.set_cookie(cookie) {
            tracing::warn!(
                cookie_name = %record.name,
                error = %err,
                "failed to seed session cookie into sync bridge webview"
            );
        }
    }
}

fn build_webview_fetch_script(request_id: &str, url: &str) -> AppResult<String> {
    let request_id_json = serde_json::to_string(request_id)?;
    let url_json = serde_json::to_string(url)?;
    Ok(format!(
        r#"(async () => {{
  const requestId = {request_id_json};
  const targetUrl = {url_json};
  const postResult = async (status, body) => {{
    const invoke = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
    if (typeof invoke === "function") {{
      await invoke("complete_webview_fetch", {{
        request_id: requestId,
        status,
        body,
      }});
    }}
  }};
  try {{
    const response = await fetch(targetUrl, {{
      method: "GET",
      credentials: "include",
      headers: {{
        "Accept": "application/json",
      }},
    }});
    const body = await response.text();
    await postResult(response.status, body);
  }} catch (err) {{
    await postResult(0, String(err));
  }}
}})();"#
    ))
}

async fn ensure_sync_bridge_window(
    app: &tauri::AppHandle,
    state: &AppState,
    account_id: &str,
    portal_subdomain: &str,
    secrets: &AccountSecrets,
    cancel: &CancellationToken,
) -> AppResult<WebviewWindow> {
    let label = sync_bridge_window_label(account_id);
    let portal_origin = Url::parse(&format!("{}/", portal_base_url(portal_subdomain)?))
        .map_err(|err| AppError::InvalidInput(format!("invalid portal origin URL: {err}")))?;

    if let Some(existing) = app.get_webview_window(&label) {
        let on_target_host = existing
            .url()
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .as_deref()
            == portal_origin.host_str();
        if on_target_host {
            seed_webview_cookies(&existing, &secrets.cookies, portal_subdomain);
            return Ok(existing);
        }
        let _ = existing.close();
    }

    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let profile_dir = state.data_dir.join("webviews").join(&label);

    let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(portal_origin))
        .title("Lectra Sync Bridge")
        .visible(false)
        .skip_taskbar(true)
        .decorations(false)
        .focused(false)
        .inner_size(800.0, 600.0)
        .position(-32000.0, -32000.0)
        .data_directory(profile_dir)
        .on_page_load(move |_window, payload| {
            if payload.event() == PageLoadEvent::Finished {
                if let Some(tx) = ready_tx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    let _ = tx.send(());
                }
            }
        })
        .build()
        .map_err(|err| {
            AppError::Windowing(format!(
                "failed to create hidden sync bridge webview: {err}"
            ))
        })?;

    seed_webview_cookies(&window, &secrets.cookies, portal_subdomain);

    tokio::select! {
        _ = cancel.cancelled() => {
            return Err(AppError::Cancelled);
        }
        _ = tokio::time::sleep(WEBVIEW_LOAD_TIMEOUT) => {
            return Err(AppError::SessionOrCloudflareChallenge(
                "timed out waiting for Udemy portal WebView2 session to initialize".to_string(),
            ));
        }
        result = ready_rx => {
            if result.is_err() {
                return Err(AppError::SessionOrCloudflareChallenge(
                    "sync bridge WebView2 closed before page load finished".to_string(),
                ));
            }
        }
    }

    // Re-seed cookies after initial portal navigation in case WebView2 initialized its cookie
    // store asynchronously on first load.
    seed_webview_cookies(&window, &secrets.cookies, portal_subdomain);
    Ok(window)
}

#[tauri::command(rename_all = "snake_case")]
pub fn complete_webview_fetch(
    state: tauri::State<'_, AppState>,
    request_id: String,
    status: u16,
    body: String,
) -> AppResult<()> {
    let response = WebviewFetchResponse {
        request_id,
        status,
        body,
    };
    let _ = state.webview_fetches.complete(response);
    Ok(())
}

pub async fn fetch_json_via_webview(
    app: &tauri::AppHandle,
    state: &AppState,
    account_id: &str,
    portal_subdomain: &str,
    secrets: &AccountSecrets,
    url: &str,
    cancel: CancellationToken,
) -> AppResult<WebviewFetchResponse> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let validated_url = validate_same_portal_url(url, portal_subdomain)?;

    if !has_valid_session_cookie(secrets) {
        return Err(AppError::SessionOrCloudflareChallenge(
            "missing authenticated Udemy session cookies; sign in again".to_string(),
        ));
    }

    let window =
        ensure_sync_bridge_window(app, state, account_id, portal_subdomain, secrets, &cancel)
            .await?;

    let request_id = Uuid::new_v4().to_string();
    let rx = state.webview_fetches.register(request_id.clone());
    let _guard = PendingFetchGuard {
        registry: state.webview_fetches.as_ref(),
        request_id: request_id.clone(),
    };

    let script = build_webview_fetch_script(&request_id, validated_url.as_str())?;
    window.eval(&script).map_err(|err| {
        AppError::SessionOrCloudflareChallenge(format!(
            "failed to execute WebView2 fetch script: {err}"
        ))
    })?;

    tokio::select! {
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        _ = tokio::time::sleep(WEBVIEW_FETCH_TIMEOUT) => Err(AppError::SessionOrCloudflareChallenge(
            "WebView2 API fetch timed out (possible Cloudflare challenge or expired session)".to_string(),
        )),
        result = rx => match result {
            Ok(resp) if resp.status == 0 => Err(AppError::SessionOrCloudflareChallenge(format!(
                "WebView2 fetch network failure: {}",
                resp.body
            ))),
            Ok(resp) => Ok(resp),
            Err(_) => Err(AppError::SessionOrCloudflareChallenge(
                "WebView2 fetch channel closed before response arrived".to_string(),
            )),
        },
    }
}

pub fn persist_synced_course(
    db: &Database,
    account_id: &str,
    course: &ParsedCourse,
) -> AppResult<()> {
    let synced_at = Utc::now().timestamp();
    db.with_tx(|tx| {
        tx.execute(
            "INSERT INTO courses (
                id,
                account_id,
                title,
                instructor_name,
                thumbnail_url,
                total_duration_sec,
                avg_rating,
                completion_ratio,
                is_drm_flagged
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id, account_id) DO UPDATE SET
                title = excluded.title,
                instructor_name = excluded.instructor_name,
                thumbnail_url = excluded.thumbnail_url,
                total_duration_sec = excluded.total_duration_sec,
                avg_rating = excluded.avg_rating,
                completion_ratio = excluded.completion_ratio,
                is_drm_flagged = excluded.is_drm_flagged",
            params![
                course.id,
                account_id,
                course.title,
                course.instructor_name,
                course.thumbnail_url,
                course.total_duration_sec,
                course.avg_rating,
                course.completion_ratio,
                i64::from(course.is_drm_flagged),
            ],
        )?;
        tx.execute(
            "UPDATE accounts SET last_sync_at = ?1 WHERE id = ?2",
            params![synced_at, account_id],
        )?;
        Ok(())
    })
}

pub fn persist_synced_curriculum(
    db: &Database,
    account_id: &str,
    course_id: i64,
    curriculum: &ParsedCurriculum,
) -> AppResult<usize> {
    let synced_at = Utc::now().timestamp();
    db.with_tx(|tx| {
        for section in &curriculum.sections {
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    course_id = excluded.course_id,
                    account_id = excluded.account_id,
                    object_index = excluded.object_index,
                    title = excluded.title",
                params![
                    section.id,
                    course_id,
                    account_id,
                    section.object_index,
                    section.title,
                ],
            )?;
        }

        for lecture in &curriculum.lectures {
            let stream_url_cache = if lecture.is_drm_protected {
                None
            } else {
                lecture.stream_url_cache.as_deref()
            };

            tx.execute(
                "INSERT INTO lectures (
                    id,
                    section_id,
                    course_id,
                    account_id,
                    object_index,
                    title,
                    asset_type,
                    duration_sec,
                    is_drm_protected,
                    stream_url_cache,
                    attachments_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    section_id = excluded.section_id,
                    course_id = excluded.course_id,
                    account_id = excluded.account_id,
                    object_index = excluded.object_index,
                    title = excluded.title,
                    asset_type = excluded.asset_type,
                    duration_sec = excluded.duration_sec,
                    is_drm_protected = excluded.is_drm_protected,
                    stream_url_cache = excluded.stream_url_cache,
                    attachments_json = excluded.attachments_json",
                params![
                    lecture.id,
                    lecture.section_id,
                    course_id,
                    account_id,
                    lecture.object_index,
                    lecture.title,
                    lecture.asset_type.as_db_str(),
                    lecture.duration_sec,
                    i64::from(lecture.is_drm_protected),
                    stream_url_cache,
                    lecture.attachments_json,
                ],
            )?;

            tx.execute(
                "DELETE FROM library_search_fts
                 WHERE lecture_id = ?1 AND source_type = ?2",
                params![lecture.id, LECTURE_TITLE_FTS_SOURCE],
            )?;
            tx.execute(
                "INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
                 VALUES (?1, ?2, ?3, 0, ?4)",
                params![
                    LECTURE_TITLE_FTS_SOURCE,
                    course_id,
                    lecture.id,
                    lecture.title,
                ],
            )?;
        }

        tx.execute(
            "UPDATE accounts SET last_sync_at = ?1 WHERE id = ?2",
            params![synced_at, account_id],
        )?;

        Ok(curriculum.lectures.len())
    })
}

async fn fetch_all_courses_pages<F, Fut>(
    initial_url: String,
    portal_subdomain: &str,
    secrets: &AccountSecrets,
    cancel: &CancellationToken,
    fetcher: &mut F,
) -> AppResult<Vec<ParsedCourse>>
where
    F: FnMut(String, AccountSecrets, String) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
{
    let mut courses = Vec::new();
    let mut next_url = Some(initial_url);
    let mut pages_fetched = 0usize;

    while let Some(url) = next_url.take() {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if pages_fetched >= MAX_SYNC_PAGES {
            break;
        }
        pages_fetched += 1;

        let validated = validate_same_portal_url(&url, portal_subdomain)?;
        let resp = fetcher(
            portal_subdomain.to_string(),
            secrets.clone(),
            validated.to_string(),
        )
        .await?;
        let (page_courses, page_next) = parse_courses_page(resp.status, &resp.body)?;
        courses.extend(page_courses);
        next_url = page_next;
    }

    Ok(courses)
}

async fn fetch_full_curriculum<F, Fut>(
    course_id: i64,
    course_is_drm_flagged: bool,
    portal_subdomain: &str,
    secrets: &AccountSecrets,
    cancel: &CancellationToken,
    fetcher: &mut F,
) -> AppResult<ParsedCurriculum>
where
    F: FnMut(String, AccountSecrets, String) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
{
    let mut combined = ParsedCurriculum::default();
    let mut current_section_id: Option<i64> = None;
    let mut next_url = Some(curriculum_items_url(portal_subdomain, course_id)?);
    let mut pages_fetched = 0usize;

    while let Some(url) = next_url.take() {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if pages_fetched >= MAX_SYNC_PAGES {
            break;
        }
        pages_fetched += 1;

        let validated = validate_same_portal_url(&url, portal_subdomain)?;
        let resp = fetcher(
            portal_subdomain.to_string(),
            secrets.clone(),
            validated.to_string(),
        )
        .await?;
        let (page_curriculum, last_section_id, page_next) = parse_curriculum_page(
            resp.status,
            &resp.body,
            current_section_id,
            course_is_drm_flagged,
        )?;
        current_section_id = last_section_id;
        combined.sections.extend(page_curriculum.sections);
        combined.lectures.extend(page_curriculum.lectures);
        next_url = page_next;
    }

    Ok(combined)
}

async fn sync_account_library_with_fetcher<F, Fut, P>(
    db: &Database,
    credentials: &dyn CredentialStore,
    account_id: &str,
    cancel: CancellationToken,
    mut on_progress: P,
    mut fetcher: F,
) -> AppResult<SyncProgress>
where
    F: FnMut(String, AccountSecrets, String) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
    P: FnMut(SyncProgress),
{
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let account = auth::get_account_from_db(db, account_id)?
        .ok_or_else(|| AppError::NotFound(format!("account '{account_id}' not found")))?;

    let secrets = auth::load_account_secrets(credentials, &account.keyring_service_key)?.unwrap_or(
        AccountSecrets {
            cookies: Vec::new(),
            access_token: None,
        },
    );

    let portal_subdomain = if secrets.cookies.is_empty() {
        auth::validate_portal_subdomain(&account.portal_subdomain)
            .map_err(|err| AppError::PortalResolutionFailed(err.to_string()))?
    } else {
        auth::resolve_portal_subdomain(&secrets.cookies)?
    };

    if portal_subdomain != account.portal_subdomain {
        let mut updated = account.clone();
        updated.portal_subdomain = portal_subdomain.clone();
        auth::upsert_account(db, &updated)?;
    }

    on_progress(SyncProgress {
        account_id: account.id.clone(),
        stage: "fetching_courses".to_string(),
        courses_synced: 0,
        total_courses: 0,
        lectures_synced: 0,
        current_course_title: None,
        message: format!("Fetching courses from {portal_subdomain}.udemy.com"),
    });

    let mut seen_course_ids = HashSet::new();
    let mut courses = Vec::new();

    let subscribed_url = subscribed_courses_url(&portal_subdomain)?;
    for course in fetch_all_courses_pages(
        subscribed_url,
        &portal_subdomain,
        &secrets,
        &cancel,
        &mut fetcher,
    )
    .await?
    {
        if seen_course_ids.insert(course.id) {
            courses.push(course);
        }
    }

    if matches!(
        account.account_type,
        AccountType::PersonalPlan | AccountType::Business | AccountType::Gale
    ) {
        let enrollments_url = subscription_course_enrollments_url(&portal_subdomain)?;
        for course in fetch_all_courses_pages(
            enrollments_url,
            &portal_subdomain,
            &secrets,
            &cancel,
            &mut fetcher,
        )
        .await?
        {
            if seen_course_ids.insert(course.id) {
                courses.push(course);
            }
        }
    }

    let total_courses = courses.len();
    let mut courses_synced = 0usize;
    let mut lectures_synced = 0usize;

    for course in &courses {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        on_progress(SyncProgress {
            account_id: account.id.clone(),
            stage: "syncing_curriculum".to_string(),
            courses_synced,
            total_courses,
            lectures_synced,
            current_course_title: Some(course.title.clone()),
            message: format!("Syncing curriculum for {}", course.title),
        });

        persist_synced_course(db, &account.id, course)?;
        let curriculum = fetch_full_curriculum(
            course.id,
            course.is_drm_flagged,
            &portal_subdomain,
            &secrets,
            &cancel,
            &mut fetcher,
        )
        .await?;
        let count = persist_synced_curriculum(db, &account.id, course.id, &curriculum)?;

        courses_synced += 1;
        lectures_synced += count;
    }

    if total_courses == 0 {
        let synced_at = Utc::now().timestamp();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE accounts SET last_sync_at = ?1 WHERE id = ?2",
                params![synced_at, account.id],
            )?;
            Ok(())
        })?;
    }

    let final_progress = SyncProgress {
        account_id: account.id,
        stage: "completed".to_string(),
        courses_synced,
        total_courses,
        lectures_synced,
        current_course_title: None,
        message: format!("Synced {courses_synced} courses and {lectures_synced} lectures"),
    };
    on_progress(final_progress.clone());
    Ok(final_progress)
}

#[tauri::command]
pub async fn sync_account_library(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    account_id: String,
    on_progress: tauri::ipc::Channel<SyncProgress>,
) -> AppResult<SyncProgress> {
    let cancel = state.tokens.child_token();
    let state_ref = state.inner();

    sync_account_library_with_fetcher(
        &state_ref.db,
        state_ref.credentials.as_ref(),
        &account_id,
        cancel.clone(),
        |progress| {
            let _ = on_progress.send(progress);
        },
        |portal, secrets, url| {
            let app = app.clone();
            let account_id = account_id.clone();
            let cancel = cancel.clone();
            async move {
                fetch_json_via_webview(
                    &app,
                    state_ref,
                    &account_id,
                    &portal,
                    &secrets,
                    &url,
                    cancel,
                )
                .await
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests;
