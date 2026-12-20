pub(crate) mod course_route;
pub mod drm;
mod payload;
mod persistence;
pub(crate) mod webview;

use std::future::Future;
use std::time::Duration;

use chrono::Utc;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::auth::{self, AccountDto, AccountSecrets, CredentialStore};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use payload::{decode_page, CoursePages, CurriculumPages, Cursor};
use persistence::{persist_synced_courses, persist_synced_curriculum};

pub const DIRECT_HTTP_USER_AGENT: &str = concat!(
    "Lectra/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/AkinciGorkem/lectra)"
);

const SUBSCRIBED_PATH: &str = "/api-2.0/users/me/subscribed-courses/";
const ENROLLMENTS_PATH: &str = "/api-2.0/users/me/subscription-course-enrollments/";
const COURSE_FIELDS: &str = "id,title,url,visible_instructors,image_480x270,estimated_content_length,avg_rating_recent,completion_ratio,course_is_drmed";
const LECTURE_FIELDS: &str =
    "id,title,object_index,asset,supplementary_assets,is_drmed,media_license_token";
const ASSET_FIELDS: &str =
    "id,title,asset_type,time_estimation,is_drmed,media_license_token,media_sources,stream_urls,drm_key_system";
const CHAPTER_FIELDS: &str = "id,title,object_index";
const QUIZ_FIELDS: &str = "id,title,object_index,type";

pub fn portal_base_url(portal_subdomain: &str) -> AppResult<String> {
    let portal = auth::validate_portal_subdomain(portal_subdomain)?;
    Ok(format!("https://{portal}.udemy.com"))
}

pub fn subscribed_courses_url(portal_subdomain: &str) -> AppResult<String> {
    let base = portal_base_url(portal_subdomain)?;
    Ok(format!(
        "{base}{SUBSCRIBED_PATH}?page_size=100&fields[course]={COURSE_FIELDS}"
    ))
}

pub fn subscription_course_enrollments_url(portal_subdomain: &str) -> AppResult<String> {
    let base = portal_base_url(portal_subdomain)?;
    Ok(format!(
        "{base}{ENROLLMENTS_PATH}?page_size=100&fields[course]={COURSE_FIELDS}"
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
        "{base}/api-2.0/courses/{course_id}/cached-subscriber-curriculum-items/?page_size=200&fields[lecture]={LECTURE_FIELDS}&fields[asset]={ASSET_FIELDS}&fields[chapter]={CHAPTER_FIELDS}&fields[quiz]={QUIZ_FIELDS}&fields[practice]={CHAPTER_FIELDS}"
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedCourse {
    pub id: i64,
    pub title: String,
    remote_course_path: Option<String>,
    pub instructor_name: Option<String>,
    pub thumbnail_url: Option<String>,
    pub total_duration_sec: i64,
    pub avg_rating: f64,
    pub completion_ratio: f64,
    pub is_drm_flagged: bool,
    drm_explicitly_clear: bool,
    metric_presence: u8,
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
    pub remote_class: String,
    pub section_id: i64,
    pub object_index: i64,
    pub title: String,
    pub asset_type: LectureAssetType,
    pub duration_sec: i64,
    pub is_drm_protected: bool,
    pub stream_url_cache: Option<String>,
    pub attachments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedCurriculum {
    pub sections: Vec<ParsedSection>,
    pub lectures: Vec<ParsedLecture>,
    pub authoritative: bool,
}

impl Default for ParsedCurriculum {
    fn default() -> Self {
        Self {
            sections: Vec::new(),
            lectures: Vec::new(),
            authoritative: true,
        }
    }
}

#[cfg(test)]
fn parse_courses_payload(status: u16, body: &str) -> AppResult<Vec<ParsedCourse>> {
    let page = decode_page(status, body, "courses")?;
    let mut courses = CoursePages::default();
    courses.parse(&page.results, "courses", 1);
    if courses.invalid > 0 {
        return Err(AppError::Sync("Invalid course identities.".into()));
    }
    Ok(courses.finalize())
}

#[cfg(test)]
fn parse_curriculum_payload(
    status: u16,
    body: &str,
    course_drm: bool,
) -> AppResult<ParsedCurriculum> {
    let page = decode_page(status, body, "curriculum")?;
    let mut combined = CurriculumPages::default();
    combined.parse_curriculum_page(&page.results, course_drm, 1)?;
    Ok(combined.curriculum)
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

    if !webview::secure_origin(&parsed)
        || parsed.fragment().is_some()
        || parsed.origin() != origin.origin()
    {
        return Err(AppError::InvalidInput(format!(
            "API URL host must match https://{expected_host}"
        )));
    }
    Ok(parsed)
}

fn check_cancel(cancel: &CancellationToken) -> AppResult<()> {
    if cancel.is_cancelled() {
        Err(AppError::Cancelled)
    } else {
        Ok(())
    }
}

async fn fetch_all_courses_pages<F, Fut>(
    initial: Url,
    pages: &mut CoursePages,
    cancel: &CancellationToken,
    fetcher: &mut F,
) -> AppResult<bool>
where
    F: FnMut(Url) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
{
    let optional = initial.path() == ENROLLMENTS_PATH;
    let endpoint = if optional {
        "subscription enrollments"
    } else {
        "purchased courses"
    };
    let mut cursor = Cursor::new(&initial);
    let mut next = Some(initial);
    let mut number = 0;
    while let Some(url) = next {
        check_cancel(cancel)?;
        let response = fetcher(url.clone()).await;
        check_cancel(cancel)?;
        let response = response?;
        number += 1;
        tracing::debug!(
            endpoint,
            page = number,
            status = response.status,
            "received Udemy page"
        );
        if optional && matches!(response.status, 403 | 404) {
            *pages = CoursePages::default();
            return Ok(false);
        }
        let page = decode_page(response.status, &response.body, endpoint)?;
        pages.parse(&page.results, endpoint, number);
        next = cursor.next(&url, page.next)?;
    }
    Ok(true)
}

enum CurriculumFailure {
    Local(AppError),
    Fatal(AppError),
}

impl From<AppError> for CurriculumFailure {
    fn from(error: AppError) -> Self {
        if matches!(error, AppError::Sync(_)) {
            Self::Local(error)
        } else {
            Self::Fatal(error)
        }
    }
}

async fn fetch_full_curriculum<F, Fut>(
    course_id: i64,
    course_is_drm_flagged: bool,
    portal_subdomain: &str,
    cancel: &CancellationToken,
    fetcher: &mut F,
) -> Result<ParsedCurriculum, CurriculumFailure>
where
    F: FnMut(Url) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
{
    let initial = validate_same_portal_url(
        &curriculum_items_url(portal_subdomain, course_id)?,
        portal_subdomain,
    )?;
    let mut cursor = Cursor::new(&initial);
    let mut next = Some(initial);
    let mut combined = CurriculumPages::default();
    let mut number = 0;
    while let Some(url) = next {
        check_cancel(cancel)?;
        let response = fetcher(url.clone()).await;
        check_cancel(cancel)?;
        let response = response.map_err(CurriculumFailure::Fatal)?;
        number += 1;
        tracing::debug!(
            course_id,
            page = number,
            status = response.status,
            "received Udemy curriculum page"
        );
        let page = decode_page(response.status, &response.body, "curriculum")?;
        combined.parse_curriculum_page(&page.results, course_is_drm_flagged, number)?;
        next = cursor.next(&url, page.next)?;
    }
    Ok(combined.curriculum)
}

fn load_sync_session(
    db: &Database,
    credentials: &dyn CredentialStore,
    account_id: &str,
) -> AppResult<(AccountDto, AccountSecrets)> {
    let mut account = auth::get_account_from_db(db, account_id)?
        .ok_or_else(|| AppError::NotFound("Account not found.".into()))?;
    let secrets = auth::load_account_secrets(credentials, &account.keyring_service_key)?
        .filter(has_valid_session_cookie)
        .ok_or_else(|| webview::session_error("Missing session cookies. Sign in again."))?;
    let portal = auth::resolve_portal_subdomain(&secrets.cookies, &account.portal_subdomain)?;
    if portal != account.portal_subdomain {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE accounts SET portal_subdomain = ?1 WHERE id = ?2",
                params![portal, account.id],
            )?;
            Ok(())
        })?;
        account.portal_subdomain = portal;
    }
    Ok((account, secrets))
}

async fn sync_account_library_with_fetcher<F, Fut, P>(
    db: &Database,
    account: &AccountDto,
    cancel: &CancellationToken,
    mut on_progress: P,
    mut fetcher: F,
) -> AppResult<SyncProgress>
where
    F: FnMut(Url) -> Fut,
    Fut: Future<Output = AppResult<WebviewFetchResponse>>,
    P: FnMut(SyncProgress),
{
    check_cancel(cancel)?;
    let portal_subdomain = account.portal_subdomain.as_str();
    let mut progress = SyncProgress {
        account_id: account.id.clone(),
        stage: "fetching_courses".into(),
        courses_synced: 0,
        total_courses: 0,
        lectures_synced: 0,
        current_course_title: None,
        message: format!("Fetching courses from {portal_subdomain}.udemy.com"),
    };
    on_progress(progress.clone());

    let mut purchased = CoursePages::default();
    let mut enrollments = CoursePages::default();
    let list_result = async {
        let subscribed_url =
            validate_same_portal_url(&subscribed_courses_url(portal_subdomain)?, portal_subdomain)?;
        fetch_all_courses_pages(subscribed_url, &mut purchased, cancel, &mut fetcher).await?;
        let enrollments_url = validate_same_portal_url(
            &subscription_course_enrollments_url(portal_subdomain)?,
            portal_subdomain,
        )?;
        fetch_all_courses_pages(enrollments_url, &mut enrollments, cancel, &mut fetcher).await
    }
    .await;
    check_cancel(cancel)?;
    purchased.append(enrollments);
    let invalid_courses = purchased.invalid;
    let courses = purchased.finalize();
    let authoritative = matches!(list_result, Ok(true)) && invalid_courses == 0;
    let saved = persist_synced_courses(db, &account.id, &courses, authoritative);
    if saved.is_ok() && (list_result.is_ok() || !courses.is_empty()) {
        progress.total_courses = courses.len();
        progress.stage = "courses_ready".into();
        progress.message = format!("Loaded {} courses", courses.len());
        on_progress(progress.clone());
    }
    list_result?;
    saved?;

    let mut failures = 0;
    let mut first_failure = None;
    for course in &courses {
        check_cancel(cancel)?;
        progress.stage = "syncing_curriculum".into();
        progress.current_course_title = Some(course.title.clone());
        progress.message = format!("Syncing curriculum for {}", course.title);
        on_progress(progress.clone());

        let protected = course.is_drm_flagged
            || db.with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT is_drm_flagged FROM courses WHERE id = ?1 AND account_id = ?2",
                    params![course.id, account.id],
                    |row| row.get(0),
                )?)
            })?;
        let result =
            fetch_full_curriculum(course.id, protected, portal_subdomain, cancel, &mut fetcher)
                .await;
        let curriculum = match result {
            Ok(curriculum) => curriculum,
            Err(CurriculumFailure::Fatal(err)) => return Err(err),
            Err(CurriculumFailure::Local(err)) => {
                failures += 1;
                tracing::warn!(course_id = course.id, "curriculum not updated");
                first_failure.get_or_insert((course.id, err));
                continue;
            }
        };
        check_cancel(cancel)?;
        progress.lectures_synced +=
            persist_synced_curriculum(db, &account.id, course.id, &curriculum)?;
        progress.courses_synced += 1;
    }

    if invalid_courses > 0 || failures > 0 {
        let mut message = format!("Incomplete sync: {failures} course curricula not updated; {invalid_courses} malformed course rows.");
        if let Some((id, reason)) = first_failure {
            use std::fmt::Write;
            let _ = write!(message, " First failed course: {id} ({reason}).");
        }
        return Err(AppError::Sync(message));
    }
    Ok(progress)
}

fn complete_sync(
    db: &Database,
    mut progress: SyncProgress,
    mut on_progress: impl FnMut(SyncProgress),
) -> AppResult<SyncProgress> {
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE accounts SET last_sync_at = ?1 WHERE id = ?2",
            params![Utc::now().timestamp(), progress.account_id],
        )?;
        Ok(())
    })?;
    progress.stage = "completed".into();
    progress.current_course_title = None;
    progress.message = format!(
        "Synced {} courses and {} lectures",
        progress.courses_synced, progress.lectures_synced
    );
    on_progress(progress.clone());
    Ok(progress)
}

fn check_sync_window(session: &webview::SessionWindow) -> AppResult<()> {
    check_cancel(&session.cancel)?;
    if session.blocked.is_cancelled() {
        return Err(webview::session_error(
            "The Udemy sync document navigated. Sign in again.",
        ));
    }
    Ok(())
}

async fn fetch_in_sync_window(
    session: &webview::SessionWindow,
    url: &Url,
) -> AppResult<WebviewFetchResponse> {
    tokio::select! {
        biased;
        _ = session.blocked.cancelled() => Err(webview::session_error("The Udemy sync document navigated. Sign in again.")),
        result = webview::fetch(&session.window, url, &session.cancel) => result,
    }
}

async fn refresh_sync_credentials(
    session: &webview::SessionWindow,
    probe: &Url,
    state: &AppState,
    account: AccountDto,
    original: &AccountSecrets,
) -> AppResult<()> {
    check_sync_window(session)?;
    let refreshed = webview::read_cookies(&session.window, probe).await?;
    check_sync_window(session)?;
    let host = probe
        .host_str()
        .ok_or_else(|| AppError::Sync("Missing portal host.".into()))?;
    let equivalent = |a: &[auth::CookieRecord], b: &[auth::CookieRecord]| {
        a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| {
                a.name == b.name
                    && a.value == b.value
                    && a.path == b.path
                    && a.secure == b.secure
                    && a.http_only == b.http_only
            })
    };
    if equivalent(
        &webview::applicable_cookies(&original.cookies, host),
        &refreshed,
    ) {
        return Ok(());
    }
    if !refreshed
        .iter()
        .any(|cookie| webview::is_session_name(&cookie.name))
    {
        return Err(webview::session_error(
            "The Udemy session expired during sync. Sign in again.",
        ));
    }
    let response = fetch_in_sync_window(session, probe).await?;
    if !auth::authenticated_probe(&response) {
        return Err(webview::session_error(
            "The refreshed Udemy session could not be verified. Sign in again.",
        ));
    }
    let cookies = webview::read_cookies(&session.window, probe).await?;
    check_sync_window(session)?;
    if !cookies.iter().any(|current| {
        webview::is_session_name(&current.name)
            && refreshed.iter().any(|prior| {
                prior.name == current.name
                    && prior.value == current.value
                    && prior.path == current.path
            })
    }) {
        return Err(webview::session_error(
            "The refreshed Udemy session changed during verification. Sign in again.",
        ));
    }
    auth::commit_account_cookies(
        &state.db,
        state.credentials.as_ref(),
        account,
        &AccountSecrets { cookies },
    )
    .map(|_| ())
}

#[tauri::command]
pub async fn sync_account_library(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    account_id: String,
    on_progress: tauri::ipc::Channel<SyncProgress>,
) -> AppResult<SyncProgress> {
    let _operation = auth::lock_account_operation(&state)?;
    let cancel = state.tokens.child_token();
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let (account, secrets) = load_sync_session(&state.db, state.credentials.as_ref(), &account_id)?;
    webview::clean_stale(&app).await?;
    let portal = validate_same_portal_url("/", &account.portal_subdomain)?;
    let probe = auth::session_probe_url(&account.portal_subdomain)?;
    let session = webview::open_sync(&app, portal, probe.clone(), &secrets.cookies, cancel).await?;
    let browser = &session;
    let emit = |progress| {
        let _ = on_progress.send(progress);
    };
    let result = async {
        let progress = sync_account_library_with_fetcher(
            &state.db,
            &account,
            &browser.cancel,
            emit,
            |url| async move { fetch_in_sync_window(browser, &url).await },
        )
        .await?;
        refresh_sync_credentials(browser, &probe, &state, account, &secrets).await?;
        check_sync_window(browser)?;
        Ok(progress)
    }
    .await;
    let progress = session.finish(result).await?;
    check_cancel(&state.tokens.root)?;
    complete_sync(&state.db, progress, emit)
}

#[cfg(test)]
mod tests;
