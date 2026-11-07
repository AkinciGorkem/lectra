use super::*;
use crate::subtitles::ingest_lecture_subtitles;

fn seed_lecture(db: &Database, course_id: i64, lecture_id: i64) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
             VALUES ('acc-1', 'Test', 'personal', 'www', 'lectra-test')",
            [],
        )?;
        conn.execute(
            "INSERT INTO courses (id, account_id, title) VALUES (?1, 'acc-1', 'Course')",
            params![course_id],
        )?;
        conn.execute(
            "INSERT INTO sections (id, course_id, account_id, object_index, title)
             VALUES (1, ?1, 'acc-1', 1, 'Section')",
            params![course_id],
        )?;
        conn.execute(
            "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type)
             VALUES (?1, 1, ?2, 'acc-1', 1, 'Lecture', 'Video')",
            params![lecture_id, course_id],
        )?;
        Ok(())
    })
    .unwrap();
}

fn note_input(
    lecture_id: i64,
    position_sec: i64,
    note_type: NoteType,
    markdown_body: &str,
) -> NoteInputDto {
    NoteInputDto {
        id: None,
        lecture_id,
        position_sec,
        transcript_anchor_text: None,
        note_type,
        markdown_body: markdown_body.to_string(),
        screenshot_path: None,
    }
}

fn count_note_fts_rows(db: &Database, lecture_id: i64) -> i64 {
    db.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*)
             FROM library_search_fts
             WHERE lecture_id = ?1
               AND source_type IN ('note', 'highlight', 'ocr_code')",
            params![lecture_id],
            |row| row.get(0),
        )?)
    })
    .unwrap()
}

#[test]
fn intro_insertion_realigns_notes_by_plus_45s_and_updates_fts_timestamps() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    let initial_vtt = concat!(
        "WEBVTT\n\n",
        "00:10.000 --> 00:15.000\n",
        "Rust ownership prevents dangling pointers across stack frames.\n\n",
        "00:35.000 --> 00:40.000\n",
        "Borrowing enforces aliasing XOR mutability at compile time.\n\n",
        "01:40.000 --> 01:46.000\n",
        "Lifetimes tie borrowed references to their owning scope.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", initial_vtt).unwrap();

    let n1 = save_anchored_note_in_db(
        &db,
        &note_input(100, 10, NoteType::Note, "Ownership alphaanchor summary"),
    )
    .unwrap();
    let n2 = save_anchored_note_in_db(
        &db,
        &note_input(100, 35, NoteType::Highlight, "Borrow betaanchor invariant"),
    )
    .unwrap();
    let n3 = save_anchored_note_in_db(
        &db,
        &note_input(
            100,
            100,
            NoteType::OcrCode,
            "fn longest<'a>(x: &'a str) -> &'a str // gammaanchor",
        ),
    )
    .unwrap();

    assert_eq!(n1.course_id, 10);
    assert_eq!(
        n1.transcript_anchor_text.as_deref(),
        Some("Rust ownership prevents dangling pointers across stack frames.")
    );
    assert_eq!(
        n2.transcript_anchor_text.as_deref(),
        Some("Borrowing enforces aliasing XOR mutability at compile time.")
    );
    assert_eq!(
        n3.transcript_anchor_text.as_deref(),
        Some("Lifetimes tie borrowed references to their owning scope.")
    );

    let shifted_vtt = concat!(
        "WEBVTT\n\n",
        "00:00.000 --> 00:45.000\n",
        "Sponsor announcement and updated course syllabus overview.\n\n",
        "00:55.000 --> 01:00.000\n",
        "Rust ownership prevents dangling pointers across stack frames.\n\n",
        "01:20.000 --> 01:25.000\n",
        "Borrowing enforces aliasing XOR mutability at compile time.\n\n",
        "02:25.000 --> 02:31.000\n",
        "Lifetimes tie borrowed references to their owning scope.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", shifted_vtt).unwrap();

    let report = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report.lecture_id, 100);
    assert_eq!(report.notes_checked, 3);
    assert_eq!(report.realigned.len(), 3);

    let expected_moves = [
        (n1.id.as_str(), 10, 55),
        (n2.id.as_str(), 35, 80),
        (n3.id.as_str(), 100, 145),
    ];
    for (entry, (note_id, old_sec, new_sec)) in report.realigned.iter().zip(expected_moves) {
        assert_eq!(entry.note_id, note_id);
        assert_eq!(entry.old_position_sec, old_sec);
        assert_eq!(entry.new_position_sec, new_sec);
        assert!(entry.similarity_score >= 0.99);
    }

    let listed = list_lecture_notes_from_db(&db, 100).unwrap();
    let positions: Vec<(&str, i64)> = listed
        .iter()
        .map(|note| (note.id.as_str(), note.position_sec))
        .collect();
    assert_eq!(
        positions,
        vec![
            (n1.id.as_str(), 55),
            (n2.id.as_str(), 80),
            (n3.id.as_str(), 145),
        ]
    );

    for (token, expected_type, expected_ms) in [
        ("alphaanchor", "note", 55_000),
        ("betaanchor", "highlight", 80_000),
        ("gammaanchor", "ocr_code", 145_000),
    ] {
        let hits = db.search_fts(token, 10).unwrap();
        assert_eq!(hits.len(), 1, "token: {token}");
        assert_eq!(hits[0].source_type, expected_type);
        assert_eq!(hits[0].timestamp_ms, expected_ms);
    }

    let second_pass = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(second_pass.notes_checked, 3);
    assert!(second_pass.realigned.is_empty());
}

#[test]
fn mid_lecture_trim_realigns_only_post_trim_notes_and_omits_unchanged_notes() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    let initial_vtt = concat!(
        "WEBVTT\n\n",
        "00:08.000 --> 00:13.000\n",
        "Configure the database connection pool before serving requests.\n\n",
        "00:25.000 --> 00:31.000\n",
        "Enable write ahead logging so readers do not block writers.\n\n",
        "00:35.000 --> 00:57.000\n",
        "Unplanned microphone troubleshooting tangent that will be edited out.\n\n",
        "01:00.000 --> 01:06.000\n",
        "Wrap multi-statement mutations inside an explicit SQLite transaction.\n\n",
        "01:32.000 --> 01:38.000\n",
        "Measure query plans with EXPLAIN QUERY PLAN before adding indexes.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", initial_vtt).unwrap();

    let pre_1 = save_anchored_note_in_db(
        &db,
        &note_input(100, 8, NoteType::Note, "Pool pretrimone reminder"),
    )
    .unwrap();
    let pre_2 = save_anchored_note_in_db(
        &db,
        &note_input(100, 25, NoteType::Highlight, "WAL pretrimtwo reminder"),
    )
    .unwrap();
    let post_1 = save_anchored_note_in_db(
        &db,
        &note_input(100, 60, NoteType::Note, "Tx posttrimone reminder"),
    )
    .unwrap();
    let post_2 = save_anchored_note_in_db(
        &db,
        &note_input(100, 92, NoteType::Highlight, "Explain posttrimtwo reminder"),
    )
    .unwrap();

    let trimmed_vtt = concat!(
        "WEBVTT\n\n",
        "00:08.000 --> 00:13.000\n",
        "Configure the database connection pool before serving requests.\n\n",
        "00:25.000 --> 00:31.000\n",
        "Enable write ahead logging so readers do not block writers.\n\n",
        "00:38.000 --> 00:44.000\n",
        "Wrap multi-statement mutations inside an explicit SQLite transaction.\n\n",
        "01:10.000 --> 01:16.000\n",
        "Measure query plans with EXPLAIN QUERY PLAN before adding indexes.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", trimmed_vtt).unwrap();

    let report = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report.notes_checked, 4);
    assert_eq!(report.realigned.len(), 2);

    assert_eq!(report.realigned[0].note_id, post_1.id);
    assert_eq!(report.realigned[0].old_position_sec, 60);
    assert_eq!(report.realigned[0].new_position_sec, 38);

    assert_eq!(report.realigned[1].note_id, post_2.id);
    assert_eq!(report.realigned[1].old_position_sec, 92);
    assert_eq!(report.realigned[1].new_position_sec, 70);

    let listed = list_lecture_notes_from_db(&db, 100).unwrap();
    let summary: Vec<(&str, i64)> = listed
        .iter()
        .map(|note| (note.id.as_str(), note.position_sec))
        .collect();
    assert_eq!(
        summary,
        vec![
            (pre_1.id.as_str(), 8),
            (pre_2.id.as_str(), 25),
            (post_1.id.as_str(), 38),
            (post_2.id.as_str(), 70),
        ]
    );

    for (token, expected_ms) in [
        ("pretrimone", 8_000),
        ("pretrimtwo", 25_000),
        ("posttrimone", 38_000),
        ("posttrimtwo", 70_000),
    ] {
        let hits = db.search_fts(token, 10).unwrap();
        assert_eq!(hits.len(), 1, "token: {token}");
        assert_eq!(hits[0].timestamp_ms, expected_ms);
    }
}

#[test]
fn edited_transcript_rephrasing_punctuation_and_multi_cue_splits_realign_accurately() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    let initial_vtt = concat!(
        "WEBVTT\n\n",
        "00:15.000 --> 00:20.000\n",
        "Borrowing enforces aliasing XOR mutability at compile time.\n\n",
        "00:40.000 --> 00:46.000\n",
        "SQLite WAL mode allows concurrent readers while a single writer appends pages.\n\n",
        "01:10.000 --> 01:15.000\n",
        "Tokio tasks must be Send to move across worker threads.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", initial_vtt).unwrap();

    let rephrased_note = save_anchored_note_in_db(
        &db,
        &note_input(100, 15, NoteType::Note, "Rephrased borrownote"),
    )
    .unwrap();
    let three_cue_note = save_anchored_note_in_db(
        &db,
        &note_input(100, 40, NoteType::Highlight, "Split walnote"),
    )
    .unwrap();
    let two_cue_note =
        save_anchored_note_in_db(&db, &note_input(100, 70, NoteType::Note, "Split tokionote"))
            .unwrap();

    let edited_vtt = concat!(
        "WEBVTT\n\n",
        "00:05.000 --> 00:10.000\n",
        "Welcome back to the systems programming course overview.\n\n",
        "00:52.000 --> 00:58.000\n",
        "Borrowing strictly enforces aliasing XOR mutability during compile-time!\n\n",
        "01:02.000 --> 01:07.000\n",
        "Next we inspect lock contention in storage engines.\n\n",
        "01:15.000 --> 01:17.000\n",
        "SQLite WAL mode\n\n",
        "01:17.000 --> 01:19.000\n",
        "allows concurrent readers\n\n",
        "01:19.000 --> 01:21.500\n",
        "while one writer appends pages.\n\n",
        "01:48.000 --> 01:50.500\n",
        "Tokio tasks must be Send\n\n",
        "01:50.500 --> 01:53.000\n",
        "to move across worker threads!\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", edited_vtt).unwrap();

    let report = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report.notes_checked, 3);
    assert_eq!(report.realigned.len(), 3);

    assert_eq!(report.realigned[0].note_id, rephrased_note.id);
    assert_eq!(report.realigned[0].old_position_sec, 15);
    assert_eq!(report.realigned[0].new_position_sec, 52);
    assert!(report.realigned[0].similarity_score >= 0.65);

    assert_eq!(report.realigned[1].note_id, three_cue_note.id);
    assert_eq!(report.realigned[1].old_position_sec, 40);
    assert_eq!(report.realigned[1].new_position_sec, 75);
    assert!(report.realigned[1].similarity_score >= 0.80);

    assert_eq!(report.realigned[2].note_id, two_cue_note.id);
    assert_eq!(report.realigned[2].old_position_sec, 70);
    assert_eq!(report.realigned[2].new_position_sec, 108);
    assert!(report.realigned[2].similarity_score >= 0.95);

    for (token, expected_ms) in [
        ("borrownote", 52_000),
        ("walnote", 75_000),
        ("tokionote", 108_000),
    ] {
        let hits = db.search_fts(token, 10).unwrap();
        assert_eq!(hits.len(), 1, "token: {token}");
        assert_eq!(hits[0].timestamp_ms, expected_ms);
    }

    let unsorted_cues = vec![
        (79_000, "while one writer appends pages.".to_string()),
        (75_000, "SQLite WAL mode".to_string()),
        (77_000, "allows concurrent readers".to_string()),
    ];
    let anchor = "SQLite WAL mode allows concurrent readers while a single writer appends pages.";
    for (_, cue_text) in &unsorted_cues {
        assert!(combined_anchor_similarity(anchor, cue_text) < 0.45);
    }
    let (matched_sec, matched_score) =
        find_best_anchor_timestamp_sec(anchor, &unsorted_cues).unwrap();
    assert_eq!(matched_sec, 75);
    assert!(matched_score >= 0.80);
}

#[test]
fn unrelated_transcript_below_threshold_and_unanchored_notes_remain_untouched() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    let unanchored = save_anchored_note_in_db(
        &db,
        &note_input(100, 18, NoteType::Note, "Unanchored noanchorone note"),
    )
    .unwrap();
    assert_eq!(unanchored.transcript_anchor_text, None);

    let low_sim_anchor =
        "Zero-cost abstractions compile directly to tight SIMD machine instructions.";
    let anchored = save_anchored_note_in_db(
        &db,
        &NoteInputDto {
            id: None,
            lecture_id: 100,
            position_sec: 42,
            transcript_anchor_text: Some(low_sim_anchor.to_string()),
            note_type: NoteType::Highlight,
            markdown_body: "Compiler lowsimnote observation".to_string(),
            screenshot_path: None,
        },
    )
    .unwrap();

    let whitespace_anchor = save_anchored_note_in_db(
        &db,
        &NoteInputDto {
            id: None,
            lecture_id: 100,
            position_sec: 60,
            transcript_anchor_text: Some("   \t\n  ".to_string()),
            note_type: NoteType::Note,
            markdown_body: "Blank anchor blankanchornote".to_string(),
            screenshot_path: None,
        },
    )
    .unwrap();
    assert_eq!(whitespace_anchor.transcript_anchor_text, None);

    let unrelated_cues = [
        (
            5_000,
            "Preheat the cast iron skillet before adding olive oil.".to_string(),
        ),
        (
            25_000,
            "Knead the sourdough dough gently for ten minutes.".to_string(),
        ),
        (
            50_000,
            "Let the loaf cool completely on a wire rack.".to_string(),
        ),
    ];
    for (_, cue_text) in &unrelated_cues {
        assert!(combined_anchor_similarity(low_sim_anchor, cue_text) < 0.45);
    }
    assert_eq!(
        find_best_anchor_timestamp_sec(low_sim_anchor, &unrelated_cues),
        None
    );

    let unrelated_vtt = concat!(
        "WEBVTT\n\n",
        "00:05.000 --> 00:10.000\n",
        "Preheat the cast iron skillet before adding olive oil.\n\n",
        "00:25.000 --> 00:30.000\n",
        "Knead the sourdough dough gently for ten minutes.\n\n",
        "00:50.000 --> 00:55.000\n",
        "Let the loaf cool completely on a wire rack.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", unrelated_vtt).unwrap();

    let report = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report.notes_checked, 1);
    assert!(report.realigned.is_empty());

    let listed = list_lecture_notes_from_db(&db, 100).unwrap();
    let summary: Vec<(&str, i64)> = listed
        .iter()
        .map(|note| (note.id.as_str(), note.position_sec))
        .collect();
    assert_eq!(
        summary,
        vec![
            (unanchored.id.as_str(), 18),
            (anchored.id.as_str(), 42),
            (whitespace_anchor.id.as_str(), 60),
        ]
    );

    for (token, expected_ms) in [
        ("noanchorone", 18_000),
        ("lowsimnote", 42_000),
        ("blankanchornote", 60_000),
    ] {
        let hits = db.search_fts(token, 10).unwrap();
        assert_eq!(hits.len(), 1, "token: {token}");
        assert_eq!(hits[0].timestamp_ms, expected_ms);
    }
}

#[test]
fn updating_note_by_id_preserves_obsidian_path_deduplicates_fts_and_lists_ascending() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    let vtt = concat!(
        "WEBVTT\n\n",
        "00:15.000 --> 00:20.000\n",
        "Opening architecture diagram walkthrough.\n\n",
        "00:45.000 --> 00:50.000\n",
        "Async mutex guards should not be held across await points.\n\n",
        "01:00.000 --> 01:05.000\n",
        "Legacy lock discussion before refactor.\n\n",
        "02:00.000 --> 02:05.000\n",
        "Closing benchmark summary for the module.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", vtt).unwrap();

    let late = save_anchored_note_in_db(
        &db,
        &note_input(100, 120, NoteType::Note, "Benchmark sharedtoken note"),
    )
    .unwrap();
    let early = save_anchored_note_in_db(
        &db,
        &note_input(100, 15, NoteType::Highlight, "Diagram sharedtoken note"),
    )
    .unwrap();
    let middle = save_anchored_note_in_db(
        &db,
        &note_input(
            100,
            60,
            NoteType::Note,
            "Initial obsoletephrase sharedtoken",
        ),
    )
    .unwrap();

    db.with_conn(|conn| {
        conn.execute(
            "UPDATE notes SET obsidian_rel_path = ?1 WHERE id = ?2",
            params!["Courses/Rust/Lecture-01.md", &middle.id],
        )?;
        Ok(())
    })
    .unwrap();

    let updated = save_anchored_note_in_db(
        &db,
        &NoteInputDto {
            id: Some(middle.id.clone()),
            lecture_id: 100,
            position_sec: 45,
            transcript_anchor_text: None,
            note_type: NoteType::OcrCode,
            markdown_body: "Refactored guard updatedphrase sharedtoken".to_string(),
            screenshot_path: Some("shots/frame-45.png".to_string()),
        },
    )
    .unwrap();

    assert_eq!(updated.id, middle.id);
    assert_eq!(updated.position_sec, 45);
    assert_eq!(updated.note_type, NoteType::OcrCode);
    assert_eq!(
        updated.obsidian_rel_path.as_deref(),
        Some("Courses/Rust/Lecture-01.md")
    );
    assert_eq!(
        updated.screenshot_path.as_deref(),
        Some("shots/frame-45.png")
    );
    assert_eq!(
        updated.transcript_anchor_text.as_deref(),
        Some("Async mutex guards should not be held across await points.")
    );

    assert!(db.search_fts("obsoletephrase", 10).unwrap().is_empty());

    let updated_hits = db.search_fts("updatedphrase", 10).unwrap();
    assert_eq!(updated_hits.len(), 1);
    assert_eq!(updated_hits[0].source_type, "ocr_code");
    assert_eq!(updated_hits[0].timestamp_ms, 45_000);

    let shared_hits = db.search_fts("sharedtoken", 10).unwrap();
    assert_eq!(shared_hits.len(), 3);
    assert_eq!(count_note_fts_rows(&db, 100), 3);

    let subtitle_hits = db.search_fts("Legacy", 10).unwrap();
    assert_eq!(subtitle_hits.len(), 1);
    assert_eq!(subtitle_hits[0].source_type, "subtitle");
    assert_eq!(subtitle_hits[0].timestamp_ms, 60_000);

    let listed = list_lecture_notes_from_db(&db, 100).unwrap();
    let ordered: Vec<(&str, i64, Option<&str>)> = listed
        .iter()
        .map(|note| {
            (
                note.id.as_str(),
                note.position_sec,
                note.obsidian_rel_path.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        ordered,
        vec![
            (early.id.as_str(), 15, None),
            (middle.id.as_str(), 45, Some("Courses/Rust/Lecture-01.md")),
            (late.id.as_str(), 120, None),
        ]
    );
}

#[test]
fn boundary_validation_rejects_negative_position_and_missing_lecture_and_handles_blank_body() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    for invalid_pos in [-1, -90] {
        assert!(matches!(
            save_anchored_note_in_db(
                &db,
                &note_input(100, invalid_pos, NoteType::Note, "Negative timestamp"),
            ),
            Err(AppError::InvalidInput(_))
        ));
    }

    assert!(matches!(
        save_anchored_note_in_db(&db, &note_input(999, 10, NoteType::Note, "Missing lecture")),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        realign_lecture_notes_in_db(&db, 999),
        Err(AppError::NotFound(_))
    ));
    assert!(list_lecture_notes_from_db(&db, 100).unwrap().is_empty());

    let blank_without_anchor =
        save_anchored_note_in_db(&db, &note_input(100, 12, NoteType::Note, "   \t\n  ")).unwrap();
    assert_eq!(blank_without_anchor.transcript_anchor_text, None);
    assert_eq!(count_note_fts_rows(&db, 100), 0);

    let report_without_anchors = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report_without_anchors.notes_checked, 0);
    assert!(report_without_anchors.realigned.is_empty());

    let initial_vtt = concat!(
        "WEBVTT\n\n",
        "00:20.000 --> 00:25.000\n",
        "Quick highlight captures quartzanchor cue text without a markdown body.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", initial_vtt).unwrap();

    let blank_highlight =
        save_anchored_note_in_db(&db, &note_input(100, 20, NoteType::Highlight, "")).unwrap();
    assert_eq!(
        blank_highlight.transcript_anchor_text.as_deref(),
        Some("Quick highlight captures quartzanchor cue text without a markdown body.")
    );
    assert_eq!(count_note_fts_rows(&db, 100), 1);

    let highlight_hits: Vec<_> = db
        .search_fts("quartzanchor", 10)
        .unwrap()
        .into_iter()
        .filter(|hit| hit.source_type == "highlight")
        .collect();
    assert_eq!(highlight_hits.len(), 1);
    assert_eq!(highlight_hits[0].timestamp_ms, 20_000);

    let shifted_vtt = concat!(
        "WEBVTT\n\n",
        "00:50.000 --> 00:55.000\n",
        "Quick highlight captures quartzanchor cue text without a markdown body.\n",
    );
    ingest_lecture_subtitles(&db, 100, "en", shifted_vtt).unwrap();

    let report = realign_lecture_notes_in_db(&db, 100).unwrap();
    assert_eq!(report.notes_checked, 1);
    assert_eq!(report.realigned.len(), 1);
    assert_eq!(report.realigned[0].note_id, blank_highlight.id);
    assert_eq!(report.realigned[0].old_position_sec, 20);
    assert_eq!(report.realigned[0].new_position_sec, 50);

    let shifted_highlight_hits: Vec<_> = db
        .search_fts("quartzanchor", 10)
        .unwrap()
        .into_iter()
        .filter(|hit| hit.source_type == "highlight")
        .collect();
    assert_eq!(shifted_highlight_hits.len(), 1);
    assert_eq!(shifted_highlight_hits[0].timestamp_ms, 50_000);
}
