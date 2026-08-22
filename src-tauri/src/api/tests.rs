use std::path::PathBuf;

use super::*;
use crate::auth::{keyring_key_for_account, save_account_cookies, upsert_account, AccountDto};

fn sample_cookie(name: &str, value: &str, domain: &str) -> CookieRecord {
    CookieRecord {
        name: name.to_string(),
        value: value.to_string(),
        domain: domain.to_string(),
        path: Some("/".to_string()),
        secure: true,
        http_only: true,
    }
}

fn assert_session_or_cloudflare_err<T: fmt::Debug>(result: AppResult<T>, context: &str) {
    let err = result.expect_err(&format!(
        "expected SessionOrCloudflareChallenge for {context}"
    ));
    assert!(
        matches!(err, AppError::SessionOrCloudflareChallenge(_)),
        "expected AppError::SessionOrCloudflareChallenge for {context}, got {err:?}"
    );
    assert_eq!(err.code(), "SESSION_OR_CLOUDFLARE_CHALLENGE");
}

fn seed_account(
    state: &AppState,
    id: &str,
    account_type: AccountType,
    portal_subdomain: &str,
    cookies: Vec<CookieRecord>,
) -> AccountDto {
    let account = AccountDto {
        id: id.to_string(),
        label: format!("Account {id}"),
        account_type,
        portal_subdomain: portal_subdomain.to_string(),
        keyring_service_key: keyring_key_for_account(id),
        last_sync_at: None,
    };
    upsert_account(&state.db, &account).unwrap();
    if !cookies.is_empty() {
        save_account_cookies(
            state.credentials.as_ref(),
            &account.keyring_service_key,
            cookies,
        )
        .unwrap();
    }
    account
}

#[test]
fn endpoint_helpers_build_expected_urls_and_reject_blocked_subdomains() {
    assert_eq!(
        subscribed_courses_url("www").unwrap(),
        "https://www.udemy.com/api-2.0/users/me/subscribed-courses?page_size=100&fields[course]=id,title,visible_instructors,image_480x270,estimated_content_length,avg_rating_recent,completion_ratio,course_is_drmed"
    );
    assert_eq!(
        subscription_course_enrollments_url("Acme").unwrap(),
        "https://acme.udemy.com/api-2.0/users/me/subscription-course-enrollments?page_size=100&fields[course]=id,title,visible_instructors,image_480x270,estimated_content_length,avg_rating_recent,completion_ratio,course_is_drmed"
    );
    assert_eq!(
        curriculum_items_url("gale", 4242).unwrap(),
        "https://gale.udemy.com/api-2.0/courses/4242/cached-subscriber-curriculum-items?page_size=200&fields[lecture]=id,title,object_index,asset,supplementary_assets,is_drmed&fields[asset]=asset_type,time_estimation,is_drmed,media_license_token,media_sources,stream_urls&fields[chapter]=id,title,object_index&fields[quiz]=id,title,object_index"
    );

    assert_eq!(
        subscribed_courses_url("trk").unwrap_err().code(),
        "INVALID_INPUT"
    );
    assert_eq!(
        curriculum_items_url("www", 0).unwrap_err().code(),
        "INVALID_INPUT"
    );
}

#[test]
fn validate_same_portal_url_rejects_cross_origin_and_accepts_relative_paths() {
    let relative =
        validate_same_portal_url("/api-2.0/users/me/subscribed-courses?page=2", "acme").unwrap();
    assert_eq!(
        relative.as_str(),
        "https://acme.udemy.com/api-2.0/users/me/subscribed-courses?page=2"
    );

    let err = validate_same_portal_url("https://evil.example/api-2.0/courses", "acme").unwrap_err();
    assert_eq!(err.code(), "INVALID_INPUT");

    let downgrade =
        validate_same_portal_url("http://acme.udemy.com/api-2.0/courses", "acme").unwrap_err();
    assert_eq!(downgrade.code(), "INVALID_INPUT");
}

#[test]
fn direct_http_user_agent_excludes_browser_and_blacklisted_mobile_tokens() {
    assert_eq!(
        DIRECT_HTTP_USER_AGENT,
        "Lectra/0.1.0 (+https://github.com/AkinciGorkem/lectra)"
    );
    assert!(DIRECT_HTTP_USER_AGENT.starts_with("Lectra/"));

    let lower = DIRECT_HTTP_USER_AGENT.to_ascii_lowercase();
    for forbidden in [
        "mozilla",
        "chrome",
        "applewebkit",
        "safari",
        "edg/",
        "firefox",
        "okhttp",
        "okhttp/4.12.0",
        "udemyandroid",
        "okhttp/4.12.0 udemyandroid",
    ] {
        assert!(
            !lower.contains(forbidden),
            "DIRECT_HTTP_USER_AGENT must not contain forbidden token '{forbidden}': {DIRECT_HTTP_USER_AGENT}"
        );
    }

    assert!(build_direct_http_client().is_ok());
}

#[test]
fn missing_results_payload_raises_explicit_cloudflare_session_error() {
    let invalid_http_200_payloads = [
        r#"{"detail": "Authentication credentials were not provided."}"#,
        r#"{}"#,
        r#"{"results": null}"#,
        r#"{"count": 0}"#,
        r#"{"results": "not-an-array"}"#,
        r#"[]"#,
    ];

    for payload in invalid_http_200_payloads {
        assert_session_or_cloudflare_err(
            parse_courses_payload(200, payload),
            &format!("parse_courses_payload HTTP 200 body={payload}"),
        );
        assert_session_or_cloudflare_err(
            parse_curriculum_payload(200, payload, false),
            &format!("parse_curriculum_payload HTTP 200 body={payload}"),
        );
    }

    assert!(parse_courses_payload(200, r#"{"results": []}"#)
        .unwrap()
        .is_empty());
    let empty_curriculum = parse_curriculum_payload(200, r#"{"results": []}"#, false).unwrap();
    assert!(empty_curriculum.sections.is_empty());
    assert!(empty_curriculum.lectures.is_empty());
}

#[test]
fn cloudflare_html_interstitial_and_rate_limit_raise_session_error() {
    let challenge_fixtures = [
        (
            403,
            "<!DOCTYPE html><html><head><title>Just a moment...</title></head><body>Enable JavaScript and cookies to continue</body></html>",
        ),
        (
            200,
            "<!DOCTYPE html><html><head><title>Just a moment...</title></head><body>Checking your browser before accessing udemy.com</body></html>",
        ),
        (
            200,
            "<html><body><div id=\"cf-challenge-running\">cf-challenge</div></body></html>",
        ),
        (
            429,
            r#"{"detail": "Request was throttled. Expected available in 60 seconds."}"#,
        ),
        (
            401,
            r#"{"detail": "Authentication credentials were not provided."}"#,
        ),
    ];

    for (status, body) in challenge_fixtures {
        assert_session_or_cloudflare_err(
            parse_courses_payload(status, body),
            &format!("parse_courses_payload status={status}"),
        );
        assert_session_or_cloudflare_err(
            parse_curriculum_payload(status, body, false),
            &format!("parse_curriculum_payload status={status}"),
        );
    }
}

#[test]
fn parse_courses_payload_parses_valid_results() {
    let valid_json = r#"{
        "results": [
            {
                "id": 1001,
                "title": "Rust Systems Programming",
                "visible_instructors": [{"display_name": "Ada Lovelace"}, {"title": "Alan Turing"}],
                "image_480x270": "https://img-c.udemycdn.com/course/480x270/1001.jpg",
                "estimated_content_length": 90,
                "avg_rating_recent": 4.85,
                "completion_ratio": 42.5,
                "course_is_drmed": false
            },
            {
                "course": {
                    "id": 1002,
                    "title": "Async Tokio Mastery",
                    "visible_instructors": [{"display_name": "Grace Hopper"}],
                    "image_480x270": "https://img-c.udemycdn.com/course/480x270/1002.jpg",
                    "estimated_content_length": 120,
                    "avg_rating_recent": 4.9,
                    "completion_ratio": 10.0
                }
            }
        ]
    }"#;

    let courses = parse_courses_payload(200, valid_json).unwrap();
    assert_eq!(courses.len(), 2);
    assert_eq!(courses[0].id, 1001);
    assert_eq!(courses[0].title, "Rust Systems Programming");
    assert_eq!(
        courses[0].instructor_name.as_deref(),
        Some("Ada Lovelace, Alan Turing")
    );
    assert_eq!(courses[0].total_duration_sec, 5400);
    assert!(!courses[0].is_drm_flagged);
    assert_eq!(courses[1].id, 1002);
    assert_eq!(courses[1].total_duration_sec, 7200);
    assert!(!courses[1].is_drm_flagged);
}

#[test]
fn parse_curriculum_payload_maps_chapters_lectures_quizzes_and_attachments() {
    let json = r#"{
        "results": [
            {"_class": "chapter", "id": 500, "object_index": 1, "title": "Foundations"},
            {
                "_class": "lecture",
                "id": 501,
                "object_index": 1,
                "title": "Ownership Basics",
                "asset": {"asset_type": "Video", "time_estimation": 420},
                "supplementary_assets": [{"id": 9001, "title": "slides.pdf"}]
            },
            {
                "_class": "lecture",
                "id": 502,
                "object_index": 2,
                "title": "Reading Guide",
                "asset": {"asset_type": "Article", "time_estimation": 180},
                "supplementary_assets": []
            },
            {
                "_class": "quiz",
                "id": 503,
                "object_index": 3,
                "title": "Borrow Checker Quiz"
            },
            {
                "_class": "quiz",
                "id": 504,
                "object_index": 4,
                "title": "Implement Ring Buffer",
                "type": "coding-problem"
            },
            {
                "_class": "practice",
                "id": 505,
                "object_index": 5,
                "title": "CLI Lab"
            }
        ]
    }"#;

    let curriculum = parse_curriculum_payload(200, json, false).unwrap();
    assert_eq!(curriculum.sections.len(), 1);
    assert_eq!(curriculum.sections[0].id, 500);
    assert_eq!(curriculum.lectures.len(), 5);
    assert_eq!(curriculum.lectures[0].asset_type, LectureAssetType::Video);
    assert_eq!(curriculum.lectures[0].duration_sec, 420);
    assert!(curriculum.lectures[0]
        .attachments_json
        .contains("slides.pdf"));
    assert_eq!(curriculum.lectures[1].asset_type, LectureAssetType::Article);
    assert_eq!(curriculum.lectures[2].asset_type, LectureAssetType::Quiz);
    assert_eq!(
        curriculum.lectures[3].asset_type,
        LectureAssetType::CodingExercise
    );
    assert_eq!(
        curriculum.lectures[4].asset_type,
        LectureAssetType::CodingExercise
    );
}

#[test]
fn course_is_drmed_propagates_protection_and_clears_stream_cache_for_all_lectures() {
    let courses_json = r#"{
        "results": [
            {
                "id": 2001,
                "title": "Protected Enterprise Course",
                "course_is_drmed": true
            },
            {
                "course": {
                    "id": 2002,
                    "title": "Wrapped Protected Course",
                    "course_is_drmed": true
                }
            }
        ]
    }"#;

    let courses = parse_courses_payload(200, courses_json).unwrap();
    assert_eq!(courses.len(), 2);
    assert!(courses[0].is_drm_flagged);
    assert!(courses[1].is_drm_flagged);

    let curriculum_json = r#"{
        "results": [
            {"_class": "chapter", "id": 2100, "object_index": 1, "title": "Protected Module"},
            {
                "_class": "lecture",
                "id": 2101,
                "object_index": 1,
                "title": "Intro Video",
                "is_drmed": false,
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 300,
                    "is_drmed": false,
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/2101-1080.mp4"}
                        ]
                    }
                }
            },
            {
                "_class": "lecture",
                "id": 2102,
                "object_index": 2,
                "title": "Deep Dive Video",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 450,
                    "media_sources": [
                        {"type": "application/x-mpegURL", "label": "720", "src": "https://cdn.example/2102-720.m3u8"}
                    ]
                }
            }
        ]
    }"#;

    let curriculum =
        parse_curriculum_payload(200, curriculum_json, courses[0].is_drm_flagged).unwrap();
    assert_eq!(curriculum.lectures.len(), 2);
    for lecture in &curriculum.lectures {
        assert!(
            lecture.is_drm_protected,
            "lecture {} should inherit course_is_drmed",
            lecture.id
        );
        assert!(
            lecture.stream_url_cache.is_none(),
            "lecture {} must not cache a stream URL when course is DRM-flagged",
            lecture.id
        );
    }
}

#[test]
fn non_drm_course_isolates_lecture_level_drm_and_preserves_highest_res_non_drm_streams() {
    let course = &parse_courses_payload(
        200,
        r#"{"results": [{"id": 2200, "title": "Mixed Course", "course_is_drmed": false}]}"#,
    )
    .unwrap()[0];
    assert!(!course.is_drm_flagged);

    let curriculum_json = r#"{
        "results": [
            {"_class": "chapter", "id": 2201, "object_index": 1, "title": "Mixed Assets"},
            {
                "_class": "lecture",
                "id": 2211,
                "object_index": 1,
                "title": "License Token Protected",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 240,
                    "media_license_token": "eyJhbGciOiJSUzI1NiJ9.drm_token",
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/2211-1080.mp4"}
                        ]
                    }
                }
            },
            {
                "_class": "lecture",
                "id": 2212,
                "object_index": 2,
                "title": "Widevine Protected",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 300,
                    "media_sources": [
                        {"type": "application/dash+xml", "drm_key_system": "widevine", "src": "https://cdn.example/2212.mpd"},
                        {"type": "video/mp4", "label": "720", "src": "https://cdn.example/2212-720.mp4"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 2213,
                "object_index": 3,
                "title": "PlayReady Protected",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 320,
                    "media_sources": [
                        {"type": "application/dash+xml", "label": "PlayReady DASH", "src": "https://cdn.example/2213-playready.mpd"},
                        {"type": "video/mp4", "label": "1080", "src": "https://cdn.example/2213-1080.mp4"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 2214,
                "object_index": 4,
                "title": "Open Progressive Video",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 500,
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "480", "file": "https://cdn.example/2214-480.mp4"},
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/2214-1080.mp4"},
                            {"type": "video/mp4", "label": "720", "file": "https://cdn.example/2214-720.mp4"}
                        ]
                    },
                    "media_sources": [
                        {"type": "application/x-mpegURL", "label": "1080", "src": "https://cdn.example/2214-1080.m3u8"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 2215,
                "object_index": 5,
                "title": "Open HLS Video",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 180,
                    "media_sources": [
                        {"type": "application/x-mpegURL", "label": "Auto", "src": "https://cdn.example/2215-auto.m3u8"},
                        {"type": "application/x-mpegURL", "label": "720p", "src": "https://cdn.example/2215-720.m3u8"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 2216,
                "object_index": 6,
                "title": "Reference Article",
                "asset": {
                    "asset_type": "Article",
                    "time_estimation": 120
                }
            }
        ]
    }"#;

    let curriculum = parse_curriculum_payload(200, curriculum_json, course.is_drm_flagged).unwrap();
    assert_eq!(curriculum.lectures.len(), 6);

    for lecture in &curriculum.lectures[..3] {
        assert!(
            lecture.is_drm_protected,
            "lecture {} should be flagged DRM-protected",
            lecture.id
        );
        assert!(
            lecture.stream_url_cache.is_none(),
            "lecture {} must have cleared stream_url_cache",
            lecture.id
        );
    }

    assert!(!curriculum.lectures[3].is_drm_protected);
    assert_eq!(
        curriculum.lectures[3].stream_url_cache.as_deref(),
        Some("https://cdn.example/2214-1080.mp4")
    );

    assert!(!curriculum.lectures[4].is_drm_protected);
    assert_eq!(
        curriculum.lectures[4].stream_url_cache.as_deref(),
        Some("https://cdn.example/2215-720.m3u8")
    );

    assert!(!curriculum.lectures[5].is_drm_protected);
    assert!(curriculum.lectures[5].stream_url_cache.is_none());
}

#[tokio::test]
async fn pending_webview_fetches_resolves_and_cleans_up_oneshot_channels() {
    let registry = PendingWebviewFetches::new();
    let rx = registry.register("req-1".to_string());

    let delivered = registry.complete(WebviewFetchResponse {
        request_id: "req-1".to_string(),
        status: 200,
        body: r#"{"results":[]}"#.to_string(),
    });
    assert!(delivered);

    let response = rx.await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, r#"{"results":[]}"#);

    let duplicate = registry.complete(WebviewFetchResponse {
        request_id: "req-1".to_string(),
        status: 200,
        body: String::new(),
    });
    assert!(!duplicate);
}

#[tokio::test]
async fn sync_account_library_persists_courses_curriculum_fts_and_is_idempotent() {
    let state = AppState::new_in_memory(PathBuf::from("test-api-sync")).unwrap();
    seed_account(
        &state,
        "acc-biz",
        AccountType::Business,
        "www",
        vec![
            sample_cookie("access_token", "tok_trk", "trk.udemy.com"),
            sample_cookie("access_token", "tok_acme", "acme.udemy.com"),
        ],
    );

    let subscribed_body = r#"{
        "results": [{
            "id": 77,
            "title": "Distributed Rust",
            "visible_instructors": [{"display_name": "K. Thompson"}],
            "image_480x270": "https://img.example/77.jpg",
            "estimated_content_length": 60,
            "avg_rating_recent": 4.7,
            "completion_ratio": 25.0
        }]
    }"#;
    let enrollments_body = r#"{
        "results": [
            {
                "id": 77,
                "title": "Distributed Rust",
                "estimated_content_length": 60
            },
            {
                "id": 88,
                "title": "SQLite Internals",
                "estimated_content_length": 45
            }
        ]
    }"#;
    let curriculum_77 = r#"{
        "results": [
            {"_class": "chapter", "id": 700, "object_index": 1, "title": "Consensus"},
            {
                "_class": "lecture",
                "id": 701,
                "object_index": 1,
                "title": "Raft Log Replication",
                "asset": {"asset_type": "Video", "time_estimation": 600},
                "supplementary_assets": [{"id": 1, "title": "raft.pdf"}]
            }
        ]
    }"#;
    let curriculum_88 = r#"{
        "results": [
            {"_class": "chapter", "id": 800, "object_index": 1, "title": "Storage"},
            {
                "_class": "lecture",
                "id": 801,
                "object_index": 1,
                "title": "WAL Checkpointing",
                "asset": {"asset_type": "Article", "time_estimation": 240}
            }
        ]
    }"#;

    let mut progress_events = Vec::new();
    let mut requested_urls = Vec::new();

    let result = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-biz",
        CancellationToken::new(),
        |event| progress_events.push(event),
        |portal, _secrets, url| {
            assert_eq!(portal, "acme");
            requested_urls.push(url.clone());
            let body = if url.contains("subscribed-courses") {
                subscribed_body
            } else if url.contains("subscription-course-enrollments") {
                enrollments_body
            } else if url.contains("/courses/77/") {
                curriculum_77
            } else {
                curriculum_88
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "test".to_string(),
                    status: 200,
                    body: body.to_string(),
                })
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(result.stage, "completed");
    assert_eq!(result.courses_synced, 2);
    assert_eq!(result.total_courses, 2);
    assert_eq!(result.lectures_synced, 2);
    assert_eq!(requested_urls.len(), 4);
    assert!(requested_urls
        .iter()
        .all(|u| u.starts_with("https://acme.udemy.com/")));
    assert!(progress_events.len() >= 4);

    let updated_account = auth::get_account_from_db(&state.db, "acc-biz")
        .unwrap()
        .unwrap();
    assert_eq!(updated_account.portal_subdomain, "acme");
    assert!(updated_account.last_sync_at.is_some());

    let fts_hits = state.db.search_fts("Raft", 10).unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].source_type, "lecture_title");
    assert_eq!(fts_hits[0].lecture_id, 701);

    state
        .db
        .with_conn(|conn| {
            conn.execute(
                "UPDATE lectures SET last_position_sec = 321, is_completed = 1 WHERE id = 701",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let resync = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-biz",
        CancellationToken::new(),
        |_| {},
        |_portal, _secrets, url| {
            let body = if url.contains("subscribed-courses") {
                subscribed_body
            } else if url.contains("subscription-course-enrollments") {
                enrollments_body
            } else if url.contains("/courses/77/") {
                curriculum_77
            } else {
                curriculum_88
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "test-2".to_string(),
                    status: 200,
                    body: body.to_string(),
                })
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(resync.lectures_synced, 2);

    let (last_pos, is_completed): (i64, i64) = state
        .db
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT last_position_sec, is_completed FROM lectures WHERE id = 701",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!((last_pos, is_completed), (321, 1));
    assert_eq!(state.db.search_fts("Raft", 10).unwrap().len(), 1);
}

#[tokio::test]
async fn sync_account_library_surfaces_cloudflare_challenge_mid_sync() {
    let state = AppState::new_in_memory(PathBuf::from("test-api-cf-mid-sync")).unwrap();
    seed_account(
        &state,
        "acc-cf",
        AccountType::Personal,
        "www",
        vec![sample_cookie("access_token", "tok_cf", ".udemy.com")],
    );

    let courses_body = r#"{
        "results": [
            {"id": 901, "title": "First Course", "course_is_drmed": false},
            {"id": 902, "title": "Second Course", "course_is_drmed": false}
        ]
    }"#;
    let first_curriculum = r#"{
        "results": [
            {"_class": "chapter", "id": 9100, "object_index": 1, "title": "Start"},
            {
                "_class": "lecture",
                "id": 9101,
                "object_index": 1,
                "title": "Welcome",
                "asset": {"asset_type": "Video", "time_estimation": 60}
            }
        ]
    }"#;

    let mid_sync_html_result = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-cf",
        CancellationToken::new(),
        |_| {},
        |_portal, _secrets, url| {
            let (status, body) = if url.contains("subscribed-courses") {
                (200, courses_body)
            } else if url.contains("/courses/901/") {
                (200, first_curriculum)
            } else {
                (
                    403,
                    "<!DOCTYPE html><html><title>Just a moment...</title></html>",
                )
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "cf-mid".to_string(),
                    status,
                    body: body.to_string(),
                })
            }
        },
    )
    .await;
    assert_session_or_cloudflare_err(mid_sync_html_result, "mid-sync Cloudflare 403 interstitial");

    let missing_results_sync = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-cf",
        CancellationToken::new(),
        |_| {},
        |_portal, _secrets, _url| async {
            Ok(WebviewFetchResponse {
                request_id: "missing-results".to_string(),
                status: 200,
                body: r#"{"detail": "Authentication credentials were not provided."}"#.to_string(),
            })
        },
    )
    .await;
    assert_session_or_cloudflare_err(
        missing_results_sync,
        "HTTP 200 missing results during course list sync",
    );

    let rate_limit_sync = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-cf",
        CancellationToken::new(),
        |_| {},
        |_portal, _secrets, url| {
            let (status, body) = if url.contains("subscribed-courses") {
                (200, courses_body)
            } else {
                (429, r#"{"detail": "Too many requests"}"#)
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "rate-limit".to_string(),
                    status,
                    body: body.to_string(),
                })
            }
        },
    )
    .await;
    assert_session_or_cloudflare_err(rate_limit_sync, "mid-sync HTTP 429 rate limit");
}

#[tokio::test]
async fn sync_account_library_persists_mixed_drm_and_non_drm_courses_with_fts() {
    let state = AppState::new_in_memory(PathBuf::from("test-api-mixed-drm-sync")).unwrap();
    seed_account(
        &state,
        "acc-mixed",
        AccountType::Personal,
        "www",
        vec![sample_cookie("access_token", "tok_mixed", ".udemy.com")],
    );

    let courses_body = r#"{
        "results": [
            {
                "id": 401,
                "title": "Enterprise Security DRM",
                "estimated_content_length": 50,
                "course_is_drmed": true
            },
            {
                "id": 402,
                "title": "Practical Rust Systems",
                "estimated_content_length": 90,
                "course_is_drmed": false
            }
        ]
    }"#;

    let curriculum_401 = r#"{
        "results": [
            {"_class": "chapter", "id": 4010, "object_index": 1, "title": "Protected"},
            {
                "_class": "lecture",
                "id": 4011,
                "object_index": 1,
                "title": "Zero Trust Architecture",
                "is_drmed": false,
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 300,
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/4011-1080.mp4"}
                        ]
                    }
                }
            }
        ]
    }"#;

    let curriculum_402 = r#"{
        "results": [
            {"_class": "chapter", "id": 4020, "object_index": 1, "title": "Core Systems"},
            {
                "_class": "lecture",
                "id": 4021,
                "object_index": 1,
                "title": "Token Locked Lab",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 240,
                    "media_license_token": "tok_drm_4021",
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/4021-1080.mp4"}
                        ]
                    }
                }
            },
            {
                "_class": "lecture",
                "id": 4022,
                "object_index": 2,
                "title": "Widevine Streaming Overview",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 260,
                    "media_sources": [
                        {"type": "application/dash+xml", "drm_key_system": "widevine", "src": "https://cdn.example/4022.mpd"},
                        {"type": "video/mp4", "label": "720", "src": "https://cdn.example/4022-720.mp4"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 4023,
                "object_index": 3,
                "title": "PlayReady Media Pipeline",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 280,
                    "media_sources": [
                        {"type": "application/dash+xml", "label": "playready", "src": "https://cdn.example/4023.mpd"}
                    ]
                }
            },
            {
                "_class": "lecture",
                "id": 4024,
                "object_index": 4,
                "title": "Lockfree Ring Buffer Walkthrough",
                "asset": {
                    "asset_type": "Video",
                    "time_estimation": 420,
                    "stream_urls": {
                        "Video": [
                            {"type": "video/mp4", "label": "480", "file": "https://cdn.example/4024-480.mp4"},
                            {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/4024-1080.mp4"}
                        ]
                    },
                    "media_sources": [
                        {"type": "application/x-mpegURL", "label": "1080", "src": "https://cdn.example/4024-1080.m3u8"}
                    ]
                }
            }
        ]
    }"#;

    let progress = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-mixed",
        CancellationToken::new(),
        |_| {},
        |_portal, _secrets, url| {
            let body = if url.contains("subscribed-courses") {
                courses_body
            } else if url.contains("/courses/401/") {
                curriculum_401
            } else {
                curriculum_402
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "mixed-drm".to_string(),
                    status: 200,
                    body: body.to_string(),
                })
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(progress.stage, "completed");
    assert_eq!(progress.courses_synced, 2);
    assert_eq!(progress.lectures_synced, 5);

    let (course_401_drm, course_402_drm): (i64, i64) = state
        .db
        .with_conn(|conn| {
            let c401: i64 = conn.query_row(
                "SELECT is_drm_flagged FROM courses WHERE id = 401 AND account_id = 'acc-mixed'",
                [],
                |row| row.get(0),
            )?;
            let c402: i64 = conn.query_row(
                "SELECT is_drm_flagged FROM courses WHERE id = 402 AND account_id = 'acc-mixed'",
                [],
                |row| row.get(0),
            )?;
            Ok((c401, c402))
        })
        .unwrap();
    assert_eq!(course_401_drm, 1);
    assert_eq!(course_402_drm, 0);

    let persisted_lectures: Vec<(i64, i64, Option<String>)> = state
        .db
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, is_drm_protected, stream_url_cache
                 FROM lectures
                 WHERE account_id = 'acc-mixed'
                 ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();

    assert_eq!(
        persisted_lectures,
        vec![
            (4011, 1, None),
            (4021, 1, None),
            (4022, 1, None),
            (4023, 1, None),
            (
                4024,
                0,
                Some("https://cdn.example/4024-1080.mp4".to_string())
            ),
        ]
    );

    let drm_fts = state.db.search_fts("Zero Trust", 10).unwrap();
    assert_eq!(drm_fts.len(), 1);
    assert_eq!(drm_fts[0].source_type, "lecture_title");
    assert_eq!(drm_fts[0].course_id, 401);
    assert_eq!(drm_fts[0].lecture_id, 4011);

    let open_fts = state.db.search_fts("Lockfree Ring", 10).unwrap();
    assert_eq!(open_fts.len(), 1);
    assert_eq!(open_fts[0].source_type, "lecture_title");
    assert_eq!(open_fts[0].course_id, 402);
    assert_eq!(open_fts[0].lecture_id, 4024);
}

#[tokio::test]
async fn sync_account_library_respects_cancellation() {
    let state = AppState::new_in_memory(PathBuf::from("test-api-cancel")).unwrap();
    seed_account(&state, "acc-cancel", AccountType::Personal, "www", vec![]);

    let cancel = CancellationToken::new();
    cancel.cancel();

    let err = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-cancel",
        cancel,
        |_| {},
        |_portal, _secrets, _url| async {
            Ok(WebviewFetchResponse {
                request_id: "never".to_string(),
                status: 200,
                body: r#"{"results":[]}"#.to_string(),
            })
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), "CANCELLED");
}

#[tokio::test]
async fn personal_account_skips_subscription_enrollments_and_follows_pagination() {
    let state = AppState::new_in_memory(PathBuf::from("test-api-personal-pages")).unwrap();
    seed_account(
        &state,
        "acc-personal",
        AccountType::Personal,
        "www",
        vec![sample_cookie("access_token", "tok_personal", ".udemy.com")],
    );

    let mut requested_urls = Vec::new();
    let progress = sync_account_library_with_fetcher(
        &state.db,
        state.credentials.as_ref(),
        "acc-personal",
        CancellationToken::new(),
        |_| {},
        |portal, _secrets, url| {
            assert_eq!(portal, "www");
            requested_urls.push(url.clone());
            let body = if url.contains("subscribed-courses") && !url.contains("page=2") {
                r#"{
                    "next": "/api-2.0/users/me/subscribed-courses?page=2",
                    "results": [{"id": 10, "title": "Course One"}]
                }"#
            } else if url.contains("subscribed-courses?page=2") {
                r#"{
                    "next": null,
                    "results": [{"id": 20, "title": "Course Two"}]
                }"#
            } else if url.contains("/courses/10/") && !url.contains("page=2") {
                r#"{
                    "next": "https://www.udemy.com/api-2.0/courses/10/cached-subscriber-curriculum-items?page=2",
                    "results": [
                        {"_class": "chapter", "id": 100, "object_index": 1, "title": "Intro"},
                        {"_class": "lecture", "id": 101, "object_index": 1, "title": "Setup", "asset": {"asset_type": "Video", "time_estimation": 90}}
                    ]
                }"#
            } else if url.contains("/courses/10/") && url.contains("page=2") {
                r#"{
                    "next": null,
                    "results": [
                        {"_class": "lecture", "id": 102, "object_index": 2, "title": "Follow-up", "asset": {"asset_type": "Video", "time_estimation": 120}}
                    ]
                }"#
            } else {
                r#"{"next": null, "results": []}"#
            };
            async move {
                Ok(WebviewFetchResponse {
                    request_id: "page".to_string(),
                    status: 200,
                    body: body.to_string(),
                })
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(progress.courses_synced, 2);
    assert_eq!(progress.lectures_synced, 2);
    assert!(requested_urls
        .iter()
        .all(|u| !u.contains("subscription-course-enrollments")));

    let section_for_second_page_lecture: i64 = state
        .db
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT section_id FROM lectures WHERE id = 102",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(section_for_second_page_lecture, 100);
}

#[test]
fn persist_synced_curriculum_clears_stream_url_cache_when_lecture_becomes_drm() {
    let state = AppState::new_in_memory(PathBuf::from("test-drm-persist")).unwrap();
    let account = seed_account(&state, "acc-drm", AccountType::Personal, "www", vec![]);

    let non_drm_course = &parse_courses_payload(
        200,
        r#"{"results":[{"id":301,"title":"Clear Course","course_is_drmed":false}]}"#,
    )
    .unwrap()[0];
    assert!(!non_drm_course.is_drm_flagged);
    persist_synced_course(&state.db, &account.id, non_drm_course).unwrap();

    let initial_curriculum = parse_curriculum_payload(
        200,
        r#"{
            "results": [
                {"_class": "chapter", "id": 3000, "object_index": 1, "title": "Intro"},
                {
                    "_class": "lecture",
                    "id": 3001,
                    "object_index": 1,
                    "title": "Lesson 1",
                    "asset": {
                        "asset_type": "Video",
                        "time_estimation": 120,
                        "stream_urls": {
                            "Video": [
                                {"type": "video/mp4", "label": "480", "file": "https://cdn.example/480.mp4"},
                                {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/1080.mp4"}
                            ]
                        }
                    }
                }
            ]
        }"#,
        non_drm_course.is_drm_flagged,
    )
    .unwrap();
    assert!(!initial_curriculum.lectures[0].is_drm_protected);
    assert_eq!(
        initial_curriculum.lectures[0].stream_url_cache.as_deref(),
        Some("https://cdn.example/1080.mp4")
    );
    persist_synced_curriculum(&state.db, &account.id, 301, &initial_curriculum).unwrap();

    let drm_course = &parse_courses_payload(
        200,
        r#"{"results":[{"id":301,"title":"Clear Course","course_is_drmed":true}]}"#,
    )
    .unwrap()[0];
    assert!(drm_course.is_drm_flagged);
    persist_synced_course(&state.db, &account.id, drm_course).unwrap();

    let drm_curriculum = parse_curriculum_payload(
        200,
        r#"{
            "results": [
                {"_class": "chapter", "id": 3000, "object_index": 1, "title": "Intro"},
                {
                    "_class": "lecture",
                    "id": 3001,
                    "object_index": 1,
                    "title": "Lesson 1",
                    "asset": {
                        "asset_type": "Video",
                        "time_estimation": 120,
                        "media_license_token": "tok_drm",
                        "stream_urls": {
                            "Video": [
                                {"type": "video/mp4", "label": "1080", "file": "https://cdn.example/1080.mp4"}
                            ]
                        }
                    }
                }
            ]
        }"#,
        drm_course.is_drm_flagged,
    )
    .unwrap();
    assert!(drm_curriculum.lectures[0].is_drm_protected);
    assert!(drm_curriculum.lectures[0].stream_url_cache.is_none());
    persist_synced_curriculum(&state.db, &account.id, 301, &drm_curriculum).unwrap();

    let (course_drm, lecture_drm, cached_url): (i64, i64, Option<String>) = state
        .db
        .with_conn(|conn| {
            let c_drm: i64 = conn.query_row(
                "SELECT is_drm_flagged FROM courses WHERE id = 301 AND account_id = 'acc-drm'",
                [],
                |row| row.get(0),
            )?;
            let (l_drm, url): (i64, Option<String>) = conn.query_row(
                "SELECT is_drm_protected, stream_url_cache FROM lectures WHERE id = 3001",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((c_drm, l_drm, url))
        })
        .unwrap();
    assert_eq!(course_drm, 1);
    assert_eq!(lecture_drm, 1);
    assert!(cached_url.is_none());
}
