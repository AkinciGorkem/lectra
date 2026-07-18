use std::fmt::Debug;
use std::path::PathBuf;

use rusqlite::{params, Connection, ErrorCode};
use uuid::Uuid;

use super::{sanitize_fts5_query, Database};

struct TempDbDir(PathBuf);

impl TempDbDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("lectra-db-test-{}", Uuid::new_v4())))
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("lectra.db")
    }
}

impl Drop for TempDbDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_constraint_violation<T: Debug>(result: rusqlite::Result<T>) {
    let err = result.expect_err("expected SQLite constraint violation");
    assert_eq!(
        err.sqlite_error_code(),
        Some(ErrorCode::ConstraintViolation),
        "unexpected error: {err}"
    );
}

fn insert_account(conn: &Connection, id: &str, account_type: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
         VALUES (?1, ?2, ?3, 'www', 'lectra-keyring')",
        params![id, format!("Account {id}"), account_type],
    )
}

fn insert_course(conn: &Connection, id: i64, account_id: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO courses (id, account_id, title) VALUES (?1, ?2, ?3)",
        params![id, account_id, format!("Course {id}")],
    )
}

fn insert_section(
    conn: &Connection,
    id: i64,
    course_id: i64,
    account_id: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO sections (id, course_id, account_id, object_index, title)
         VALUES (?1, ?2, ?3, 1, ?4)",
        params![id, course_id, account_id, format!("Section {id}")],
    )
}

fn insert_lecture(
    conn: &Connection,
    id: i64,
    section_id: i64,
    course_id: i64,
    account_id: &str,
    asset_type: &str,
    offline_status: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, offline_status)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)",
        params![
            id,
            section_id,
            course_id,
            account_id,
            format!("Lecture {id}"),
            asset_type,
            offline_status,
        ],
    )
}

fn table_count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

#[test]
fn file_backed_open_enables_wal_and_foreign_keys_and_reopens_idempotently() {
    let temp_dir = TempDbDir::new();
    let db_path = temp_dir.db_path();

    let db = Database::open(&db_path).unwrap();
    let applied_at = db
        .with_conn(|conn| {
            let journal_mode: String =
                conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
            assert_eq!(foreign_keys, 1);
            assert_eq!(table_count(conn, "schema_migrations"), 1);
            let applied_at: i64 = conn.query_row(
                "SELECT applied_at FROM schema_migrations WHERE version = 1",
                [],
                |row| row.get(0),
            )?;
            insert_account(conn, "acc-persist", "personal")?;
            Ok(applied_at)
        })
        .unwrap();

    drop(db);

    let reopened = Database::open(&db_path).unwrap();
    reopened
        .with_conn(|conn| {
            let journal_mode: String =
                conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
            assert_eq!(foreign_keys, 1);
            assert_eq!(table_count(conn, "schema_migrations"), 1);
            let reopened_applied_at: i64 = conn.query_row(
                "SELECT applied_at FROM schema_migrations WHERE version = 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(reopened_applied_at, applied_at);
            let label: String = conn.query_row(
                "SELECT label FROM accounts WHERE id = 'acc-persist'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(label, "Account acc-persist");
            Ok(())
        })
        .unwrap();

    drop(reopened);
    let dir_path = temp_dir.0.clone();
    drop(temp_dir);
    assert!(!dir_path.exists());
}

#[test]
fn deleting_account_cascades_across_all_dependent_tables() {
    let db = Database::open_in_memory().unwrap();

    db.with_conn(|conn| {
        for (idx, account_id) in ["acc-1", "acc-2"].into_iter().enumerate() {
            let offset = i64::try_from(idx + 1).unwrap() * 100;
            insert_account(conn, account_id, "personal")?;
            insert_course(conn, offset + 1, account_id)?;
            insert_section(conn, offset + 2, offset + 1, account_id)?;
            insert_lecture(
                conn,
                offset + 3,
                offset + 2,
                offset + 1,
                account_id,
                "Video",
                "complete",
            )?;
            conn.execute(
                "INSERT INTO subtitle_cues (lecture_id, lang, start_ms, end_ms, raw_text, repaired_text)
                 VALUES (?1, 'en', 0, 2000, 'raw 1', 'repaired 1'),
                        (?1, 'en', 2000, 4000, 'raw 2', 'repaired 2')",
                params![offset + 3],
            )?;
            conn.execute(
                "INSERT INTO notes (id, course_id, lecture_id, position_sec, note_type, markdown_body, updated_at)
                 VALUES (?1, ?2, ?3, 12, 'note', 'key takeaway', 1700000000)",
                params![format!("note-{account_id}"), offset + 1, offset + 3],
            )?;
            conn.execute(
                "INSERT INTO download_queue (lecture_id, status) VALUES (?1, 'pending')",
                params![offset + 3],
            )?;
        }

        conn.execute("DELETE FROM accounts WHERE id = 'acc-1'", [])?;
        assert_eq!(table_count(conn, "accounts"), 1);
        assert_eq!(table_count(conn, "courses"), 1);
        assert_eq!(table_count(conn, "sections"), 1);
        assert_eq!(table_count(conn, "lectures"), 1);
        assert_eq!(table_count(conn, "subtitle_cues"), 2);
        assert_eq!(table_count(conn, "notes"), 1);
        assert_eq!(table_count(conn, "download_queue"), 1);

        conn.execute("DELETE FROM accounts WHERE id = 'acc-2'", [])?;
        for table in [
            "accounts",
            "courses",
            "sections",
            "lectures",
            "subtitle_cues",
            "notes",
            "download_queue",
        ] {
            assert_eq!(table_count(conn, table), 0, "orphaned rows left in {table}");
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn check_constraints_reject_invalid_values_and_accept_valid_values() {
    let db = Database::open_in_memory().unwrap();

    db.with_conn(|conn| {
        assert_constraint_violation(insert_account(conn, "acc-bad", "enterprise"));
        for (idx, account_type) in ["personal", "personal_plan", "business", "gale"]
            .into_iter()
            .enumerate()
        {
            insert_account(conn, &format!("acc-{idx}"), account_type)?;
        }

        insert_course(conn, 10, "acc-0")?;
        insert_section(conn, 20, 10, "acc-0")?;

        assert_constraint_violation(insert_lecture(
            conn, 100, 20, 10, "acc-0", "Audio", "none",
        ));
        for (idx, asset_type) in ["Video", "Article", "Quiz", "CodingExercise"]
            .into_iter()
            .enumerate()
        {
            let id = 101 + i64::try_from(idx).unwrap();
            insert_lecture(conn, id, 20, 10, "acc-0", asset_type, "none")?;
        }

        assert_constraint_violation(insert_lecture(
            conn, 200, 20, 10, "acc-0", "Video", "paused",
        ));
        for (idx, offline_status) in [
            "none",
            "queued",
            "downloading",
            "complete",
            "missing_files",
            "error",
        ]
        .into_iter()
        .enumerate()
        {
            let id = 201 + i64::try_from(idx).unwrap();
            insert_lecture(conn, id, 20, 10, "acc-0", "Video", offline_status)?;
        }

        assert_constraint_violation(conn.execute(
            "INSERT INTO notes (id, course_id, lecture_id, position_sec, note_type, markdown_body, updated_at)
             VALUES ('note-bad', 10, 101, 5, 'bookmark', 'body', 1700000000)",
            [],
        ));
        for (idx, note_type) in ["note", "highlight", "ocr_code"].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO notes (id, course_id, lecture_id, position_sec, note_type, markdown_body, updated_at)
                 VALUES (?1, 10, 101, 5, ?2, 'body', 1700000000)",
                params![format!("note-{idx}"), note_type],
            )?;
        }

        assert_constraint_violation(conn.execute(
            "INSERT INTO download_queue (lecture_id, status) VALUES (101, 'cancelled')",
            [],
        ));
        for (idx, status) in [
            "pending",
            "scheduled_night",
            "active",
            "paused",
            "completed",
            "failed",
        ]
        .into_iter()
        .enumerate()
        {
            let lecture_id = 201 + i64::try_from(idx).unwrap();
            conn.execute(
                "INSERT INTO download_queue (lecture_id, status) VALUES (?1, ?2)",
                params![lecture_id, status],
            )?;
        }

        Ok(())
    })
    .unwrap();
}

#[test]
fn download_queue_enforces_unique_lecture_id() {
    let db = Database::open_in_memory().unwrap();

    db.with_conn(|conn| {
        insert_account(conn, "acc-1", "personal")?;
        insert_course(conn, 1, "acc-1")?;
        insert_section(conn, 10, 1, "acc-1")?;
        insert_lecture(conn, 1001, 10, 1, "acc-1", "Video", "queued")?;
        insert_lecture(conn, 1002, 10, 1, "acc-1", "Video", "queued")?;

        conn.execute(
            "INSERT INTO download_queue (lecture_id, status) VALUES (1001, 'pending')",
            [],
        )?;
        assert_constraint_violation(conn.execute(
            "INSERT INTO download_queue (lecture_id, status) VALUES (1001, 'active')",
            [],
        ));
        conn.execute(
            "INSERT INTO download_queue (lecture_id, status) VALUES (1002, 'pending')",
            [],
        )?;

        assert_eq!(table_count(conn, "download_queue"), 2);
        Ok(())
    })
    .unwrap();
}

#[test]
fn fts5_matches_diacritics_prefixes_and_sanitized_operator_queries() {
    let db = Database::open_in_memory().unwrap();

    db.index_fts_entry(
        "subtitle",
        10,
        101,
        1_000,
        "Polishing your résumé at a quiet café",
    )
    .unwrap();
    db.index_fts_entry(
        "subtitle",
        10,
        102,
        2_000,
        "Building über fast asynchronous pipelines",
    )
    .unwrap();
    db.index_fts_entry(
        "note",
        10,
        103,
        3_000,
        "Rust: async AND NOT drop test harness",
    )
    .unwrap();

    let resume_hits = db.search_fts("resume", 10).unwrap();
    assert_eq!(resume_hits.len(), 1);
    assert_eq!(resume_hits[0].lecture_id, 101);
    assert!(resume_hits[0].snippet.contains("<mark>résumé</mark>"));

    let accented_hits = db.search_fts("résumé cafe", 10).unwrap();
    assert_eq!(accented_hits.len(), 1);
    assert_eq!(accented_hits[0].lecture_id, 101);

    let uber_hits = db.search_fts("uber", 10).unwrap();
    assert_eq!(uber_hits.len(), 1);
    assert_eq!(uber_hits[0].lecture_id, 102);

    let prefix_hits = db.search_fts("asynchron pipe", 10).unwrap();
    assert_eq!(prefix_hits.len(), 1);
    assert_eq!(prefix_hits[0].lecture_id, 102);
    assert!(prefix_hits[0].snippet.contains("<mark>asynchronous</mark>"));

    let raw_operator_query = "rust: async AND NOT 'drop' (test)";
    assert_eq!(
        sanitize_fts5_query(raw_operator_query),
        "\"rust\"* \"async\"* \"AND\"* \"NOT\"* \"drop\"* \"test\"*"
    );
    let operator_hits = db.search_fts(raw_operator_query, 10).unwrap();
    assert_eq!(operator_hits.len(), 1);
    assert_eq!(operator_hits[0].lecture_id, 103);

    assert!(db
        .search_fts("   ::: () '' \"\" ---", 10)
        .unwrap()
        .is_empty());
    assert!(db.search_fts("resume", 0).unwrap().is_empty());
}

#[test]
fn fts5_delete_helpers_remove_only_targeted_rows() {
    let db = Database::open_in_memory().unwrap();

    db.index_fts_entry("subtitle", 1, 10, 5_000, "ownership subtitle")
        .unwrap();
    db.index_fts_entry("note", 1, 10, 5_000, "ownership note")
        .unwrap();
    db.index_fts_entry("highlight", 1, 10, 5_000, "ownership highlight")
        .unwrap();
    db.index_fts_entry("ocr_code", 1, 10, 5_000, "ownership ocr_code")
        .unwrap();
    db.index_fts_entry("note", 1, 10, 9_000, "ownership later note")
        .unwrap();
    db.index_fts_entry("note", 1, 20, 5_000, "ownership other lecture")
        .unwrap();

    assert_eq!(db.delete_fts_for_note(10, 5_000).unwrap(), 3);

    let mut remaining: Vec<(String, i64, i64)> = db
        .search_fts("ownership", 10)
        .unwrap()
        .into_iter()
        .map(|hit| (hit.source_type, hit.lecture_id, hit.timestamp_ms))
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            ("note".to_string(), 10, 9_000),
            ("note".to_string(), 20, 5_000),
            ("subtitle".to_string(), 10, 5_000),
        ]
    );

    assert_eq!(db.delete_fts_for_lecture(10).unwrap(), 2);

    let after_lecture_delete = db.search_fts("ownership", 10).unwrap();
    assert_eq!(after_lecture_delete.len(), 1);
    assert_eq!(after_lecture_delete[0].lecture_id, 20);
    assert_eq!(after_lecture_delete[0].source_type, "note");
}

#[test]
fn study_sessions_composite_primary_key_and_upsert() {
    let db = Database::open_in_memory().unwrap();

    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES ('2026-04-01', 10, 300, 1)",
            [],
        )?;

        assert_constraint_violation(conn.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES ('2026-04-01', 10, 120, 1)",
            [],
        ));

        conn.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES ('2026-04-01', 10, 450, 2)
             ON CONFLICT(day_iso, course_id) DO UPDATE SET
                 watched_seconds = watched_seconds + excluded.watched_seconds,
                 pomodoros_completed = pomodoros_completed + excluded.pomodoros_completed",
            [],
        )?;

        let (watched, pomodoros): (i64, i64) = conn.query_row(
            "SELECT watched_seconds, pomodoros_completed
             FROM study_sessions
             WHERE day_iso = '2026-04-01' AND course_id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((watched, pomodoros), (750, 3));
        assert_eq!(table_count(conn, "study_sessions"), 1);

        conn.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES ('2026-04-01', 20, 180, 1), ('2026-04-02', 10, 240, 1)",
            [],
        )?;
        assert_eq!(table_count(conn, "study_sessions"), 3);

        Ok(())
    })
    .unwrap();
}
