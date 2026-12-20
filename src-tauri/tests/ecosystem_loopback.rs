use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use lectra_lib::analytics::StudyHeatmapDto;
use lectra_lib::ecosystem::server::{
    build_router, HandoffEventPayload, HandoffResponse, LocalServerState, PAIRING_HEADER_NAME,
};
use lectra_lib::ecosystem::wasm::{run_wasm_plugin_export_in_state, BUILTIN_SYLLABUS_PLUGIN_ID};
use lectra_lib::library::CourseSummaryDto;
use lectra_lib::notes_obsidian::{save_anchored_note_in_db, NoteDto, NoteInputDto, NoteType};
use lectra_lib::search_ai::{index_lecture_cue_embeddings, SearchResultDto};
use lectra_lib::state::AppState;
use reqwest::{Client, Method, StatusCode, Url};
use rusqlite::params;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        Self(std::env::temp_dir().join(format!("lectra-ecosystem-it-{label}-{}", Uuid::new_v4())))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct LoopbackTestServer {
    base_url: String,
    app_state: AppState,
    handoff_rx: mpsc::UnboundedReceiver<HandoffEventPayload>,
    client: Client,
    _data_dir: TempDirGuard,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl LoopbackTestServer {
    async fn start(label: &str) -> Self {
        let data_dir = TempDirGuard::new(label);
        let app_state = AppState::new_in_memory(data_dir.0.clone()).expect("init AppState");
        let (handoff_tx, handoff_rx) = mpsc::unbounded_channel();

        let mut server_state = LocalServerState::from_app_state(&app_state, None);
        server_state.handoff_tx = Some(handoff_tx);

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind ephemeral loopback port");
        let addr = listener.local_addr().expect("read bound socket addr");

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let router = build_router(server_state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        let client = Client::builder()
            .no_proxy()
            .build()
            .expect("build loopback reqwest client");

        Self {
            base_url: format!("http://{addr}"),
            app_state,
            handoff_rx,
            client,
            _data_dir: data_dir,
            shutdown_tx: Some(shutdown_tx),
            server_task: Some(server_task),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn post_mcp(&self, token: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(self.url("/mcp"))
            .header(PAIRING_HEADER_NAME, token)
            .json(&body)
            .send()
            .await
            .expect("POST /mcp");
        let status = response.status();
        let json_body: Value = response.json().await.expect("parse MCP JSON response");
        (status, json_body)
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for LoopbackTestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            handle.abort();
        }
    }
}

fn parse_mcp_tool_content<T: DeserializeOwned>(rpc_response: &Value) -> T {
    assert!(
        rpc_response.get("error").is_none(),
        "unexpected JSON-RPC error: {rpc_response}"
    );
    let text = rpc_response["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP tool response must contain result.content[0].text");
    serde_json::from_str(text).expect("deserialize MCP tool text payload")
}

#[tokio::test]
async fn unauthenticated_and_wrong_token_requests_return_401() {
    let mut server = LoopbackTestServer::start("auth-401").await;
    let initial_token = server.app_state.current_pairing_token().unwrap();
    let wrong_prefix = if initial_token.starts_with('a') {
        'b'
    } else {
        'a'
    };
    let wrong_token = format!("{wrong_prefix}{}", &initial_token[1..]);

    let handoff_body = json!({
        "url": "https://www.udemy.com/course/rust-systems/learn/lecture/42",
        "title": "Unauthorized attempt"
    });
    let mcp_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize"
    });

    let token_variants: [Option<&str>; 3] = [None, Some(""), Some(wrong_token.as_str())];

    for token in token_variants {
        let mut health_req = server.client.get(server.url("/api/v1/health"));
        let mut handoff_req = server
            .client
            .post(server.url("/api/v1/handoff"))
            .json(&handoff_body);
        let mut mcp_req = server.client.post(server.url("/mcp")).json(&mcp_body);

        if let Some(value) = token {
            health_req = health_req.header(PAIRING_HEADER_NAME, value);
            handoff_req = handoff_req.header(PAIRING_HEADER_NAME, value);
            mcp_req = mcp_req.header(PAIRING_HEADER_NAME, value);
        }

        for (label, resp) in [
            ("GET /api/v1/health", health_req.send().await.unwrap()),
            ("POST /api/v1/handoff", handoff_req.send().await.unwrap()),
            ("POST /mcp", mcp_req.send().await.unwrap()),
        ] {
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{label} with token={token:?} must return 401"
            );
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["error"], "unauthorized");
        }
        assert_eq!(
            server.handoff_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty),
            "unauthorized handoff must not emit an event"
        );
    }

    server.shutdown().await;
}

#[tokio::test]
async fn cors_options_preflight_is_allowed_without_token() {
    let server = LoopbackTestServer::start("cors-preflight").await;

    let response = server
        .client
        .request(Method::OPTIONS, server.url("/api/v1/handoff"))
        .header("Origin", "chrome-extension://abcdefghijklmnop")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "X-Lectra-Pairing-Token, Content-Type",
        )
        .send()
        .await
        .expect("OPTIONS /api/v1/handoff");

    assert!(
        response.status().is_success(),
        "CORS preflight without token must succeed, got {}",
        response.status()
    );
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_some(),
        "missing Access-Control-Allow-Origin header"
    );

    let allowed_headers = response
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(
        allowed_headers.contains("x-lectra-pairing-token"),
        "expected X-Lectra-Pairing-Token in allowed headers, got '{allowed_headers}'"
    );
    assert!(
        allowed_headers.contains("content-type"),
        "expected Content-Type in allowed headers, got '{allowed_headers}'"
    );

    let allowed_methods = response
        .headers()
        .get("access-control-allow-methods")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_uppercase();
    assert!(
        allowed_methods.contains("POST"),
        "expected POST in allowed methods, got '{allowed_methods}'"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn pairing_token_rotation_immediately_invalidates_previous_token() {
    let server = LoopbackTestServer::start("token-rotation").await;
    let initial_token = server.app_state.current_pairing_token().unwrap();

    let ok_before = server
        .client
        .get(server.url("/api/v1/health"))
        .header(PAIRING_HEADER_NAME, &initial_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_before.status(), StatusCode::OK);
    let health_json: Value = ok_before.json().await.unwrap();
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["app"], "lectra");

    let rotated_token = server.app_state.rotate_pairing_token().unwrap();
    assert_ne!(initial_token, rotated_token);

    let old_health = server
        .client
        .get(server.url("/api/v1/health"))
        .header(PAIRING_HEADER_NAME, &initial_token)
        .send()
        .await
        .unwrap();
    assert_eq!(old_health.status(), StatusCode::UNAUTHORIZED);

    let old_handoff = server
        .client
        .post(server.url("/api/v1/handoff"))
        .header(PAIRING_HEADER_NAME, &initial_token)
        .json(&json!({ "url": "https://www.udemy.com/course/rust-systems/learn/lecture/42" }))
        .send()
        .await
        .unwrap();
    assert_eq!(old_handoff.status(), StatusCode::UNAUTHORIZED);

    let (old_mcp_status, _) = server
        .post_mcp(
            &initial_token,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
        )
        .await;
    assert_eq!(old_mcp_status, StatusCode::UNAUTHORIZED);

    let new_health = server
        .client
        .get(server.url("/api/v1/health"))
        .header(PAIRING_HEADER_NAME, &rotated_token)
        .send()
        .await
        .unwrap();
    assert_eq!(new_health.status(), StatusCode::OK);

    server.shutdown().await;
}

#[tokio::test]
async fn authenticated_handoff_matches_shared_url_cases() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct HandoffCase {
        url: String,
        course_slug: Option<String>,
        lecture_id: Option<i64>,
    }

    let cases: Vec<HandoffCase> =
        serde_json::from_str(include_str!("handoff-urls.json")).expect("parse handoff URL cases");
    assert!(!cases.is_empty(), "handoff URL fixture must contain cases");

    let mut server = LoopbackTestServer::start("handoff").await;
    let token = server.app_state.current_pairing_token().unwrap();
    let endpoint = server.url("/api/v1/handoff");
    let title = "Ownership and Borrowing";

    for HandoffCase {
        url,
        course_slug,
        lecture_id,
    } in cases
    {
        let resp = server
            .client
            .post(&endpoint)
            .header(PAIRING_HEADER_NAME, &token)
            .json(&json!({ "url": url, "title": title }))
            .send()
            .await
            .unwrap_or_else(|err| panic!("POST handoff for {url:?}: {err}"));

        let accepted = course_slug.is_some();
        let expected_status = if accepted {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        };
        assert_eq!(resp.status(), expected_status, "status for {url:?}");

        let body: HandoffResponse = resp
            .json()
            .await
            .unwrap_or_else(|err| panic!("decode handoff response for {url:?}: {err}"));
        assert_eq!(body.accepted, accepted, "acceptance for {url:?}");
        assert_eq!(body.course_slug, course_slug, "course for {url:?}");
        assert_eq!(body.lecture_id, lecture_id, "lecture for {url:?}");

        if accepted {
            let event = server
                .handoff_rx
                .try_recv()
                .unwrap_or_else(|err| panic!("expected one handoff event for {url:?}: {err}"));
            let normalized_url = Url::parse(url.trim()).expect("parse accepted fixture URL");
            assert_eq!(event.url, normalized_url.as_str(), "event URL for {url:?}");
            assert_eq!(event.title.as_deref(), Some(title), "title for {url:?}");
            assert_eq!(
                event.course_slug, body.course_slug,
                "event course for {url:?}"
            );
            assert_eq!(
                event.lecture_id, body.lecture_id,
                "event lecture for {url:?}"
            );
        }

        assert_eq!(
            server.handoff_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty),
            "unexpected extra handoff event for {url:?}"
        );
    }

    server.shutdown().await;
}

#[tokio::test]
async fn authenticated_mcp_initialize_tools_list_and_tools_call_query_sqlite() {
    let server = LoopbackTestServer::start("mcp-sqlite").await;
    let token = server.app_state.current_pairing_token().unwrap();
    let db = &server.app_state.db;

    let cue_text = "Tokio uses a work stealing runtime for asynchronous Rust tasks.";
    db.with_tx(|tx| {
        tx.execute(
            "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
             VALUES ('acc-1', 'Personal', 'personal', 'www.udemy.com', 'lectra-acc-1')",
            [],
        )?;
        tx.execute(
            "INSERT INTO courses (id, account_id, title, instructor_name, total_duration_sec, avg_rating, completion_ratio, last_accessed_at)
             VALUES
                (101, 'acc-1', 'Rust Async Systems', 'Carol Nichols', 7200, 4.9, 0.5, 1773200000),
                (102, 'acc-1', 'TypeScript Architecture', 'Dan Abramov', 3600, 4.6, 0.25, 1773100000)",
            [],
        )?;
        tx.execute(
            "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
             VALUES (1001, 101, 'acc-1', 1, 'Tokio Internals', 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, last_position_sec, is_completed)
             VALUES (5001, 1001, 101, 'acc-1', 1, 'Work-Stealing Runtime', 'Video', 900, 450, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO subtitle_cues (lecture_id, lang, start_ms, end_ms, raw_text, repaired_text)
             VALUES (5001, 'en', 12000, 16000, ?1, ?1)",
            params![cue_text],
        )?;
        tx.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES
                ('2026-03-10', 101, 1800, 2),
                ('2026-03-11', 101, 3600, 3)",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    db.index_fts_entry("subtitle", 101, 5001, 12_000, cue_text)
        .unwrap();
    let indexed = index_lecture_cue_embeddings(db, &server.app_state.embedder, 5001).unwrap();
    assert_eq!(indexed, 1);

    let saved_note = save_anchored_note_in_db(
        db,
        &NoteInputDto {
            id: Some("note-mcp-1".to_string()),
            lecture_id: 5001,
            position_sec: 12,
            transcript_anchor_text: None,
            note_type: NoteType::Note,
            markdown_body: "Keep blocking I/O off Tokio worker threads via spawn_blocking."
                .to_string(),
            screenshot_path: None,
        },
    )
    .unwrap();
    assert_eq!(saved_note.id, "note-mcp-1");

    let (init_status, init_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "clientInfo": { "name": "lectra-test", "version": "0.1.0" }
                }
            }),
        )
        .await;
    assert_eq!(init_status, StatusCode::OK);
    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "lectra-mcp");
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());

    let (list_status, list_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            }),
        )
        .await;
    assert_eq!(list_status, StatusCode::OK);
    let tool_names: HashSet<&str> = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        tool_names,
        HashSet::from([
            "lectra_search_library",
            "lectra_list_courses",
            "lectra_get_lecture_notes",
            "lectra_get_study_summary",
        ])
    );

    let (search_status, search_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "lectra_search_library",
                    "arguments": {
                        "query": "work stealing runtime",
                        "mode": "hybrid"
                    }
                }
            }),
        )
        .await;
    assert_eq!(search_status, StatusCode::OK);
    let search_hits: Vec<SearchResultDto> = parse_mcp_tool_content(&search_resp);
    let subtitle_hit = search_hits
        .iter()
        .find(|hit| hit.lecture_id == 5001 && hit.source_type == "subtitle")
        .expect("expected hybrid subtitle search hit");
    assert_eq!(subtitle_hit.course_title, "Rust Async Systems");
    assert_eq!(subtitle_hit.lecture_title, "Work-Stealing Runtime");
    assert_eq!(subtitle_hit.match_source, "hybrid");

    let (courses_status, courses_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "lectra_list_courses",
                    "arguments": {
                        "search": "Rust",
                        "min_rating": 4.8
                    }
                }
            }),
        )
        .await;
    assert_eq!(courses_status, StatusCode::OK);
    let courses: Vec<CourseSummaryDto> = parse_mcp_tool_content(&courses_resp);
    assert_eq!(courses.len(), 1);
    assert_eq!(courses[0].id, 101);
    assert_eq!(courses[0].title, "Rust Async Systems");

    let (notes_status, notes_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "lectra_get_lecture_notes",
                    "arguments": {
                        "lecture_id": 5001
                    }
                }
            }),
        )
        .await;
    assert_eq!(notes_status, StatusCode::OK);
    let notes: Vec<NoteDto> = parse_mcp_tool_content(&notes_resp);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, "note-mcp-1");
    assert_eq!(notes[0].position_sec, 12);
    assert!(notes[0].markdown_body.contains("spawn_blocking"));
    assert_eq!(notes[0].transcript_anchor_text.as_deref(), Some(cue_text));

    let (summary_status, summary_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "lectra_get_study_summary",
                    "arguments": {
                        "year": 2026
                    }
                }
            }),
        )
        .await;
    assert_eq!(summary_status, StatusCode::OK);
    let summary: StudyHeatmapDto = parse_mcp_tool_content(&summary_resp);
    assert_eq!(summary.year, 2026);
    assert_eq!(summary.total_watched_seconds, 5400);
    assert_eq!(summary.total_pomodoros, 5);
    assert_eq!(summary.active_days, 2);
    assert_eq!(summary.longest_streak_days, 2);

    let (unknown_status, unknown_resp) = server
        .post_mcp(
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "lectra/unknown_method"
            }),
        )
        .await;
    assert_eq!(unknown_status, StatusCode::OK);
    assert_eq!(unknown_resp["id"], 7);
    assert!(unknown_resp.get("result").is_none());
    assert_eq!(unknown_resp["error"]["code"], -32601);

    server.shutdown().await;
}

#[test]
fn wasm_plugin_export_runs_sandboxed_over_seeded_course() {
    let data_dir = TempDirGuard::new("wasm-export");
    let state = AppState::new_in_memory(data_dir.0.clone()).expect("init AppState");

    state
        .db
        .with_tx(|tx| {
            tx.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-wasm', 'Work', 'business', 'acme.udemy.com', 'lectra-acc-wasm')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, instructor_name, total_duration_sec, completion_ratio)
                 VALUES (701, 'acc-wasm', 'Sandboxed WebAssembly Plugins', 'Lin Clark', 5400, 0.75)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                 VALUES
                    (7101, 701, 'acc-wasm', 1, 'Extism Host Architecture', 0),
                    (7102, 701, 'acc-wasm', 2, 'Memory Limits and Timeouts', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, last_position_sec, is_completed)
                 VALUES
                    (7201, 7101, 701, 'acc-wasm', 1, 'Linear Memory Isolation', 'Video', 600, 600, 1),
                    (7202, 7102, 701, 'acc-wasm', 1, 'Disallowing Network Hosts', 'Video', 480, 240, 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO notes (id, course_id, lecture_id, position_sec, transcript_anchor_text, note_type, markdown_body, updated_at)
                 VALUES ('note-wasm-1', 701, 7201, 90, 'no WASI imports', 'note', 'Export plugins run with zero host permissions.', 1773200000)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let exported = run_wasm_plugin_export_in_state(&state, BUILTIN_SYLLABUS_PLUGIN_ID, 701)
        .expect("run sandboxed WASM plugin export");

    assert_eq!(exported.plugin_id, BUILTIN_SYLLABUS_PLUGIN_ID);
    assert_eq!(exported.course_id, 701);
    assert!(exported
        .content
        .starts_with("# Lectra WASM Export\n\n```json\n"));
    assert!(exported.content.ends_with("\n```\n"));
    assert!(exported.content.contains("Sandboxed WebAssembly Plugins"));
    assert!(exported.content.contains("Extism Host Architecture"));
    assert!(exported.content.contains("Memory Limits and Timeouts"));
    assert!(exported.content.contains("Linear Memory Isolation"));
    assert!(exported
        .content
        .contains("Export plugins run with zero host permissions."));

    let saved_path = PathBuf::from(exported.saved_path.expect("saved_path present"));
    assert!(saved_path.is_file());
    assert_eq!(
        std::fs::read_to_string(&saved_path).unwrap(),
        exported.content
    );
}
