use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, PoisonError, RwLock};

use axum::extract::{Request, State};
use axum::http::{header, HeaderName, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Local};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tauri::{Emitter, Manager};
use tokio::sync::mpsc;
use tower_http::cors::{Any, CorsLayer};
use url::Url;

use crate::analytics;
use crate::api::course_route::locale;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::library::{self, CourseFilterDto};
use crate::notes_obsidian;
use crate::search_ai::{self, SearchMode, StaticEmbeddingModel};
use crate::state::{AppState, Subsystem};

pub const LOCAL_SERVER_PORT: u16 = 47720;
pub const PAIRING_HEADER_NAME: &str = "X-Lectra-Pairing-Token";
pub const HANDOFF_COURSE_URL_EVENT: &str = "lectra://handoff-course-url";

const PAIRING_HEADER_LOWER: HeaderName = HeaderName::from_static("x-lectra-pairing-token");
const PAIRING_TOKEN_CREDENTIAL_KEY: &str = "local_pairing_token";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const BLOCKED_UDEMY_SUBDOMAINS: &[&str] = &["trk", "analytics", "events", "pixel"];

const JSONRPC_INVALID_REQUEST: i32 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i32 = -32601;
const JSONRPC_INVALID_PARAMS: i32 = -32602;
const JSONRPC_INTERNAL_ERROR: i32 = -32603;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTokenDto {
    pub token: String,
    pub endpoint: String,
    pub header_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub url: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffResponse {
    pub accepted: bool,
    pub course_slug: Option<String>,
    pub lecture_id: Option<i64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedHandoffUrl {
    pub normalized_url: String,
    pub host: String,
    pub course_slug: Option<String>,
    pub lecture_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffEventPayload {
    pub url: String,
    pub title: Option<String>,
    pub course_slug: Option<String>,
    pub lecture_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct LocalServerState {
    pub db: Database,
    pub embedder: Arc<StaticEmbeddingModel>,
    pub pairing_token: Arc<RwLock<String>>,
    pub handoff_tx: Option<mpsc::UnboundedSender<HandoffEventPayload>>,
    pub app_handle: Option<tauri::AppHandle>,
}

impl LocalServerState {
    pub fn from_app_state(state: &AppState, app_handle: Option<tauri::AppHandle>) -> Self {
        Self {
            db: state.db.clone(),
            embedder: state.embedder.clone(),
            pairing_token: state.pairing_token.clone(),
            handoff_tx: None,
            app_handle,
        }
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
struct McpToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize)]
struct SearchLibraryToolArgs {
    query: String,
    #[serde(default)]
    mode: Option<SearchMode>,
}

#[derive(Debug, Deserialize)]
struct GetLectureNotesToolArgs {
    lecture_id: i64,
}

#[derive(Debug, Default, Deserialize)]
struct GetStudySummaryToolArgs {
    #[serde(default)]
    year: Option<i32>,
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn parse_udemy_course_url(raw: &str) -> AppResult<ParsedHandoffUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("URL must not be empty".to_string()));
    }

    let parsed =
        Url::parse(trimmed).map_err(|err| AppError::InvalidInput(format!("invalid URL: {err}")))?;

    if parsed.scheme() != "https" {
        return Err(AppError::InvalidInput(
            "only https:// Udemy URLs are permitted".to_string(),
        ));
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::InvalidInput(
            "URL must not contain embedded credentials".to_string(),
        ));
    }

    if parsed.port().is_some() {
        return Err(AppError::InvalidInput(
            "URL must use the default HTTPS port".into(),
        ));
    }

    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| AppError::InvalidInput("URL is missing a valid host".to_string()))?;

    if host != "udemy.com" {
        let subdomain = host.strip_suffix(".udemy.com").ok_or_else(|| {
            AppError::InvalidInput(format!("host '{host}' is not a Udemy domain"))
        })?;
        if BLOCKED_UDEMY_SUBDOMAINS.contains(&subdomain) || !is_valid_dns_label(subdomain) {
            return Err(AppError::InvalidInput(format!(
                "host '{host}' is not an allowed Udemy portal"
            )));
        }
    }

    let invalid_course = || AppError::InvalidInput("URL must point to a Udemy course page".into());
    let mut parts = parsed.path_segments().ok_or_else(invalid_course)?;
    let root = parts.next().ok_or_else(invalid_course)?;
    let marker = if locale(root) {
        parts.next().ok_or_else(invalid_course)?
    } else {
        root
    };
    if !marker.eq_ignore_ascii_case("course") {
        return Err(invalid_course());
    }
    let key = parts
        .next()
        .filter(|key| {
            !key.is_empty()
                && !key.as_bytes().windows(3).any(|part| {
                    part.eq_ignore_ascii_case(b"%2f") || part.eq_ignore_ascii_case(b"%5c")
                })
        })
        .ok_or_else(invalid_course)?;
    let course_slug = if key.eq_ignore_ascii_case("draft") {
        let id = parts
            .next()
            .and_then(positive_decimal)
            .ok_or_else(invalid_course)?;
        format!("draft/{id}")
    } else {
        key.to_owned()
    };

    let lecture_id = match (parts.next(), parts.next(), parts.next()) {
        (Some(learn), Some(lecture), Some(id))
            if learn.eq_ignore_ascii_case("learn")
                && lecture.eq_ignore_ascii_case("lecture")
                && matches!(parts.next(), None | Some(""))
                && parts.next().is_none() =>
        {
            positive_decimal(id)
                .and_then(|id| id.parse().ok())
                .filter(|id| *id <= 9_007_199_254_740_991)
        }
        _ => None,
    };

    Ok(ParsedHandoffUrl {
        normalized_url: parsed.to_string(),
        host,
        course_slug: Some(course_slug),
        lecture_id,
    })
}

fn positive_decimal(raw: &str) -> Option<&str> {
    let canonical = raw.trim_start_matches('0');
    (!canonical.is_empty() && canonical.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(canonical)
}

#[must_use]
pub fn constant_time_token_eq(expected: &str, provided: &str) -> bool {
    if expected.is_empty() || provided.is_empty() {
        return false;
    }
    bool::from(expected.as_bytes().ct_eq(provided.as_bytes()))
}

fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response()
}

pub async fn require_pairing_token(
    State(state): State<LocalServerState>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::OPTIONS {
        return next.run(request).await;
    }

    let Some(provided) = request
        .headers()
        .get(&PAIRING_HEADER_LOWER)
        .and_then(|value| value.to_str().ok())
    else {
        return unauthorized_response();
    };

    let Ok(expected) = state.pairing_token.read().map(|guard| guard.clone()) else {
        return unauthorized_response();
    };

    if !constant_time_token_eq(&expected, provided) {
        return unauthorized_response();
    }

    next.run(request).await
}

pub fn build_router(state: LocalServerState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE, PAIRING_HEADER_LOWER]);

    Router::new()
        .route("/api/v1/health", get(health_handler))
        .route("/api/v1/handoff", post(handoff_handler))
        .route("/mcp", post(mcp_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_pairing_token,
        ))
        .layer(cors)
        .with_state(state)
}

async fn health_handler() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "app": "lectra",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn handoff_handler(
    State(state): State<LocalServerState>,
    Json(payload): Json<HandoffRequest>,
) -> (StatusCode, Json<HandoffResponse>) {
    let parsed = match parse_udemy_course_url(&payload.url) {
        Ok(parsed) => parsed,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(HandoffResponse {
                    accepted: false,
                    course_slug: None,
                    lecture_id: None,
                    message: err.to_string(),
                }),
            );
        }
    };

    let event = HandoffEventPayload {
        url: parsed.normalized_url,
        title: payload.title,
        course_slug: parsed.course_slug.clone(),
        lecture_id: parsed.lecture_id,
    };

    if let Some(tx) = &state.handoff_tx {
        let _ = tx.send(event.clone());
    }

    if let Some(app) = &state.app_handle {
        if let Err(err) = app.emit_to("main", HANDOFF_COURSE_URL_EVENT, &event) {
            tracing::warn!(error = %err, "failed to emit handoff course URL event to main window");
        }
        if let Some(window) = app.get_webview_window("main") {
            if let Err(err) = window.unminimize() {
                tracing::warn!(error = %err, "failed to unminimize main window on handoff");
            }
            if let Err(err) = window.show() {
                tracing::warn!(error = %err, "failed to show main window on handoff");
            }
            if let Err(err) = window.set_focus() {
                tracing::warn!(error = %err, "failed to focus main window on handoff");
            }
        }
    }

    (
        StatusCode::OK,
        Json(HandoffResponse {
            accepted: true,
            course_slug: parsed.course_slug,
            lecture_id: parsed.lecture_id,
            message: "handoff accepted".to_string(),
        }),
    )
}

fn mcp_tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "lectra_search_library",
                "description": "Search Lectra's local SQLite FTS5 and semantic index across lecture subtitles and notes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Search query text."
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["lexical", "semantic", "hybrid"],
                            "default": "hybrid",
                            "description": "Ranking strategy."
                        }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "lectra_list_courses",
                "description": "List and filter courses stored in the local Lectra library.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "account_id": { "type": "string" },
                        "search": { "type": "string" },
                        "drm_only": { "type": "boolean" },
                        "offline_only": { "type": "boolean" },
                        "min_rating": { "type": "number", "minimum": 0.0, "maximum": 5.0 },
                        "sort_by": {
                            "type": "string",
                            "enum": [
                                "last_accessed",
                                "title",
                                "duration_asc",
                                "duration_desc",
                                "rating_desc",
                                "completion_desc",
                                "roadmap_order"
                            ]
                        },
                        "limit": { "type": "integer", "minimum": 1 },
                        "offset": { "type": "integer", "minimum": 0 }
                    }
                }
            },
            {
                "name": "lectra_get_lecture_notes",
                "description": "Retrieve timestamp-anchored notes, highlights, and OCR code snippets for a lecture.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "lecture_id": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Numeric lecture identifier."
                        }
                    },
                    "required": ["lecture_id"]
                }
            },
            {
                "name": "lectra_get_study_summary",
                "description": "Retrieve study heatmap statistics, total watch time, pomodoros, and streaks for a year.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "year": {
                            "type": "integer",
                            "minimum": 2000,
                            "maximum": 2100,
                            "description": "Calendar year; defaults to the current local year."
                        }
                    }
                }
            }
        ]
    })
}

fn wrap_mcp_text_result(payload: &impl Serialize) -> Result<Value, (i32, String)> {
    let text = serde_json::to_string(payload).map_err(|err| {
        (
            JSONRPC_INTERNAL_ERROR,
            format!("serialization failed: {err}"),
        )
    })?;
    Ok(json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ]
    }))
}

fn map_app_error_to_rpc(err: AppError) -> (i32, String) {
    match err {
        AppError::InvalidInput(msg) => (JSONRPC_INVALID_PARAMS, msg),
        other => (JSONRPC_INTERNAL_ERROR, other.to_string()),
    }
}

fn execute_mcp_tool_call(
    db: &Database,
    embedder: &StaticEmbeddingModel,
    params: McpToolCallParams,
) -> Result<Value, (i32, String)> {
    let args_value = if params.arguments.is_null() {
        json!({})
    } else {
        params.arguments
    };

    match params.name.as_str() {
        "lectra_search_library" => {
            let args: SearchLibraryToolArgs = serde_json::from_value(args_value)
                .map_err(|err| (JSONRPC_INVALID_PARAMS, format!("invalid arguments: {err}")))?;
            if args.query.trim().is_empty() {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    "query must not be empty".to_string(),
                ));
            }
            let results = search_ai::search_library_in_db(
                db,
                embedder,
                &args.query,
                args.mode.unwrap_or_default(),
            )
            .map_err(map_app_error_to_rpc)?;
            wrap_mcp_text_result(&results)
        }
        "lectra_list_courses" => {
            let filter: CourseFilterDto = serde_json::from_value(args_value)
                .map_err(|err| (JSONRPC_INVALID_PARAMS, format!("invalid arguments: {err}")))?;
            let courses =
                library::query_courses_in_db(db, &filter).map_err(map_app_error_to_rpc)?;
            wrap_mcp_text_result(&courses)
        }
        "lectra_get_lecture_notes" => {
            let args: GetLectureNotesToolArgs = serde_json::from_value(args_value)
                .map_err(|err| (JSONRPC_INVALID_PARAMS, format!("invalid arguments: {err}")))?;
            if args.lecture_id <= 0 {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    "lecture_id must be positive".to_string(),
                ));
            }
            let notes = notes_obsidian::list_lecture_notes_from_db(db, args.lecture_id)
                .map_err(map_app_error_to_rpc)?;
            wrap_mcp_text_result(&notes)
        }
        "lectra_get_study_summary" => {
            let args: GetStudySummaryToolArgs = serde_json::from_value(args_value)
                .map_err(|err| (JSONRPC_INVALID_PARAMS, format!("invalid arguments: {err}")))?;
            let today = Local::now().date_naive();
            let year = args.year.unwrap_or_else(|| today.year());
            let summary = analytics::get_study_heatmap_in_db(db, year, today)
                .map_err(map_app_error_to_rpc)?;
            wrap_mcp_text_result(&summary)
        }
        unknown => Err((JSONRPC_INVALID_PARAMS, format!("unknown tool: {unknown}"))),
    }
}

async fn mcp_handler(
    State(state): State<LocalServerState>,
    Json(req): Json<JsonRpcRequest>,
) -> Json<JsonRpcResponse> {
    let id = req.id.unwrap_or(Value::Null);

    if req.jsonrpc != "2.0" {
        return Json(JsonRpcResponse::err(
            id,
            JSONRPC_INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }

    match req.method.as_str() {
        "initialize" => Json(JsonRpcResponse::ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "lectra-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )),
        "notifications/initialized" | "ping" => Json(JsonRpcResponse::ok(id, json!({}))),
        "tools/list" => Json(JsonRpcResponse::ok(id, mcp_tool_definitions())),
        "tools/call" => {
            let Some(raw_params) = req.params else {
                return Json(JsonRpcResponse::err(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "missing params for tools/call",
                ));
            };
            let call_params: McpToolCallParams = match serde_json::from_value(raw_params) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return Json(JsonRpcResponse::err(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        format!("invalid tools/call params: {err}"),
                    ));
                }
            };

            let db = state.db.clone();
            let embedder = state.embedder.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                execute_mcp_tool_call(&db, &embedder, call_params)
            })
            .await;

            match outcome {
                Ok(Ok(result)) => Json(JsonRpcResponse::ok(id, result)),
                Ok(Err((code, message))) => Json(JsonRpcResponse::err(id, code, message)),
                Err(err) => Json(JsonRpcResponse::err(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("tool task failed: {err}"),
                )),
            }
        }
        other => Json(JsonRpcResponse::err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}

pub fn spawn_local_server(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        tracing::warn!("AppState unavailable during setup; local HTTP server not started");
        return;
    };

    let app_state = state.inner().clone();
    if let Ok(Some(saved_token)) = app_state
        .credentials
        .load_secret(PAIRING_TOKEN_CREDENTIAL_KEY)
    {
        if !saved_token.trim().is_empty() {
            let mut guard = app_state
                .pairing_token
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = saved_token;
        }
    }

    let cancel = app_state.tokens.subsystem_child(Subsystem::HttpServer);
    let server_state = LocalServerState::from_app_state(&app_state, Some(app.clone()));
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, LOCAL_SERVER_PORT));

    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(err) => {
                tracing::warn!(
                    address = %addr,
                    error = %err,
                    "failed to bind local ecosystem HTTP server; another instance may already be running"
                );
                return;
            }
        };

        tracing::info!(address = %addr, "local ecosystem HTTP/MCP server listening");
        let router = build_router(server_state);
        if let Err(err) = axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
        {
            tracing::warn!(error = %err, "local ecosystem HTTP server exited with error");
        } else {
            tracing::info!("local ecosystem HTTP server stopped cleanly");
        }
    });
}

pub fn rotate_and_format_pairing_token(state: &AppState) -> AppResult<PairingTokenDto> {
    let token = state.rotate_pairing_token()?;
    if let Err(err) = state
        .credentials
        .store_secret(PAIRING_TOKEN_CREDENTIAL_KEY, &token)
    {
        tracing::warn!(
            error = %err,
            "failed to persist rotated local pairing token to credential store"
        );
    }

    Ok(PairingTokenDto {
        token,
        endpoint: format!("http://{}:{LOCAL_SERVER_PORT}", Ipv4Addr::LOCALHOST),
        header_name: PAIRING_HEADER_NAME.to_string(),
    })
}

#[tauri::command]
pub fn generate_local_pairing_token(
    state: tauri::State<'_, AppState>,
) -> AppResult<PairingTokenDto> {
    rotate_and_format_pairing_token(&state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_token_eq_rejects_empty_and_mismatched_tokens() {
        assert!(!constant_time_token_eq("", ""));
        assert!(!constant_time_token_eq("secret-token", ""));
        assert!(!constant_time_token_eq("", "secret-token"));
        assert!(!constant_time_token_eq("secret-token", "secret-tokeN"));
        assert!(!constant_time_token_eq(
            "secret-token",
            "secret-token-extra"
        ));
        assert!(constant_time_token_eq(
            "secret-token-123",
            "secret-token-123"
        ));
    }

    #[test]
    fn handoff_url_contract_matches_companion() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Case {
            url: String,
            course_slug: Option<String>,
            lecture_id: Option<i64>,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../tests/handoff-urls.json")).unwrap();
        for case in cases {
            let actual = parse_udemy_course_url(&case.url);
            if case.course_slug.is_none() {
                assert!(
                    matches!(actual, Err(AppError::InvalidInput(_))),
                    "{}",
                    case.url
                );
            } else {
                let parsed = actual.unwrap_or_else(|err| panic!("{}: {err}", case.url));
                assert_eq!(parsed.course_slug, case.course_slug, "{}", case.url);
                assert_eq!(parsed.lecture_id, case.lecture_id, "{}", case.url);
            }
        }
    }

    #[test]
    fn parse_udemy_course_url_extracts_slug_and_lecture_id_and_rejects_unsafe_hosts() {
        let lecture = parse_udemy_course_url(
            "https://acme.udemy.com/course/rust-systems/learn/lecture/424242#overview",
        )
        .unwrap();
        assert_eq!(lecture.host, "acme.udemy.com");
        assert_eq!(lecture.course_slug.as_deref(), Some("rust-systems"));
        assert_eq!(lecture.lecture_id, Some(424242));

        let course_only = parse_udemy_course_url("https://udemy.com/course/async-tokio/").unwrap();
        assert_eq!(course_only.host, "udemy.com");
        assert_eq!(course_only.course_slug.as_deref(), Some("async-tokio"));
        assert_eq!(course_only.lecture_id, None);

        for invalid in [
            "",
            "http://www.udemy.com/course/rust/",
            "https://trk.udemy.com/course/rust/",
            "https://analytics.udemy.com/course/rust/",
            "https://evil-udemy.com/course/rust/",
            "https://udemy.com.evil.com/course/rust/",
            "https://a.b.udemy.com/course/rust/",
            "https://user:pass@www.udemy.com/course/rust/",
            "javascript:alert(1)",
        ] {
            assert!(
                parse_udemy_course_url(invalid).is_err(),
                "expected '{invalid}' to be rejected"
            );
        }
    }
}
