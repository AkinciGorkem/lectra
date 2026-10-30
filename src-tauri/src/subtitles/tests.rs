use super::*;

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

#[test]
fn virtualized_dom_out_of_order_vtt_sorts_by_start_and_end_and_deduplicates() {
    let raw = concat!(
        "\u{feff}WEBVTT - Virtualized Transcript\r\n",
        "\r\n",
        "NOTE scraped from recycled DOM nodes\r\n",
        "ignored second line\r\n",
        "\r\n",
        "STYLE\r\n",
        "::cue { color: white; }\r\n",
        "\r\n",
        "REGION\r\n",
        "id:bottom width:80%\r\n",
        "\r\n",
        "cue-late\r\n",
        "00:01:05.5 --> 00:01:08.25 align:start position:10%\r\n",
        "Late recycled cue.\r\n",
        "\r\n",
        "00:05.000 --> 00:09.000\r\n",
        "Same start, longer overlap.\r\n",
        "\r\n",
        "00:05.000 --> 00:07.500\r\n",
        "Same start, shorter overlap.\r\n",
        "\r\n",
        "00:01.000 --> 00:03.000\r\n",
        "First cue in lecture.\r\n",
        "\r\n",
        "00:05.000 --> 00:07.500\r\n",
        "same start, shorter overlap.\r\n",
        "\r\n",
        "00:06.000 --> 00:08.500\r\n",
        "Overlapping bridge cue.\r\n",
        "\r\n",
        "cue-dup\r\n",
        "00:01:05.500 --> 00:01:08.250\r\n",
        "Late   recycled\r\ncue.\r\n",
    );

    let cues = parse_subtitles(raw);
    let summary: Vec<(i64, i64, &str)> = cues
        .iter()
        .map(|cue| (cue.start_ms, cue.end_ms, cue.raw_text.as_str()))
        .collect();

    assert_eq!(
        summary,
        vec![
            (1_000, 3_000, "First cue in lecture."),
            (5_000, 7_500, "Same start, shorter overlap."),
            (5_000, 9_000, "Same start, longer overlap."),
            (6_000, 8_500, "Overlapping bridge cue."),
            (65_500, 68_250, "Late recycled cue."),
        ]
    );
}

#[test]
fn virtualized_dom_out_of_order_srt_sorts_and_deduplicates_scroll_recycled_cues() {
    let raw = concat!(
        "42\n",
        "00:00:12,400 --> 00:00:15,100\n",
        "Deploy to post gres\n",
        "with migrations.\n",
        "\n",
        "7\n",
        "00:00:02,000 --> 00:00:04,500\n",
        "Welcome to the module.\n",
        "\n",
        "19\n",
        "00:00:06,000 --> 00:00:10,000\n",
        "Longer overlapping cue.\n",
        "\n",
        "18\n",
        "00:00:06,000 --> 00:00:08,000\n",
        "Shorter overlapping cue.\n",
        "\n",
        "99\n",
        "00:00:12,400 --> 00:00:15,100\n",
        "DEPLOY TO POST GRES WITH MIGRATIONS.\n",
        "\n",
        "100\n",
        "00:00:02,000 --> 00:00:04,500\n",
        "Welcome to the module.\n",
        "101\n",
        "00:00:07,000 --> 00:00:09,250\n",
        "Back-to-back cue without blank line.\n",
    );

    let cues = parse_subtitles(raw);
    let summary: Vec<(i64, i64, &str, &str)> = cues
        .iter()
        .map(|cue| {
            (
                cue.start_ms,
                cue.end_ms,
                cue.raw_text.as_str(),
                cue.repaired_text.as_str(),
            )
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            (
                2_000,
                4_500,
                "Welcome to the module.",
                "Welcome to the module.",
            ),
            (
                6_000,
                8_000,
                "Shorter overlapping cue.",
                "Shorter overlapping cue.",
            ),
            (
                6_000,
                10_000,
                "Longer overlapping cue.",
                "Longer overlapping cue.",
            ),
            (
                7_000,
                9_250,
                "Back-to-back cue without blank line.",
                "Back-to-back cue without blank line.",
            ),
            (
                12_400,
                15_100,
                "Deploy to post gres with migrations.",
                "Deploy to Postgres with migrations.",
            ),
        ]
    );
}

#[test]
fn glossary_repairs_all_terms_across_mixed_case_whitespace_and_punctuation() {
    let cases = [
        ("numb pie", "NumPy"),
        ("(NUMB PIE),", "(NumPy),"),
        ("Jupiter notebook", "Jupyter Notebook"),
        ("Open \"jUpItEr   NoTeBoOk\"!", "Open \"Jupyter Notebook\"!"),
        ("cargo clip py", "cargo clippy"),
        ("Run `Cargo\tClip  Py`;", "Run `cargo clippy`;"),
        ("use effect", "useEffect"),
        ("[Use Effect] hook?", "[useEffect] hook?"),
        ("post gres", "Postgres"),
        ("\"POST GRES\"!", "\"Postgres\"!"),
        ("type script", "TypeScript"),
        ("Migrate to Type Script:", "Migrate to TypeScript:"),
        ("svelte runes", "Svelte runes"),
        ("Reactive (SVELTE RUNES).", "Reactive (Svelte runes)."),
        ("web view 2", "WebView2"),
        ("Embed Web  View 2!", "Embed WebView2!"),
        ("sql lite", "SQLite"),
        ("Query SQL\tLite.", "Query SQLite."),
        ("java script", "JavaScript"),
        ("Modern JAVA SCRIPT,", "Modern JavaScript,"),
    ];

    for (input, expected) in cases {
        assert_eq!(
            repair_technical_glossary(input),
            expected,
            "input: {input:?}"
        );
    }

    let combined = "Combine (numb pie), \"post gres\"!, cargo clip py, use effect, Jupiter notebook, type script, svelte runes, web view 2, sql lite, and java script.";
    assert_eq!(
        repair_technical_glossary(combined),
        "Combine (NumPy), \"Postgres\"!, cargo clippy, useEffect, Jupyter Notebook, TypeScript, Svelte runes, WebView2, SQLite, and JavaScript."
    );
}

#[test]
fn glossary_respects_word_boundaries_and_separator_safety() {
    let unchanged = [
        "",
        "   --- ... () []   ",
        "unnumb pies",
        "numb_pie",
        "numb-pie",
        "numb.pie",
        "jupiter notebooks",
        "cargo clip python",
        "use effective hooks",
        "postgresql",
        "post-gres",
        "post gresql",
        "type_script",
        "type-script",
        "type scriptable",
        "svelte runestones",
        "web view 20",
        "sql literal",
        "java scripted",
    ];

    for input in unchanged {
        assert_eq!(
            repair_technical_glossary(input),
            input,
            "glossary corrupted boundary-protected input: {input:?}"
        );
    }
}

#[test]
fn parse_preserves_generics_while_stripping_vtt_inline_tags_and_decoding_entities() {
    let raw = concat!(
        "WEBVTT\n\n",
        "00:01.000 --> 00:04.000\n",
        "<v Instructor><i>Return</i> <c.color.yellow>Vec<String></c> <00:01:02.500>and Record<string, number>\n\n",
        "00:04.500 --> 00:07.000\n",
        "<b>Check</b> a < b<br/>then compare &quot;x &lt; y &amp;&amp; z &gt; w&quot; in &apos;type script&apos; &#39;ok&#39;&nbsp;&lrm;&rlm;\n\n",
        "00:07.500 --> 00:10.000\n",
        "<lang en><font color=\"#fff\">Use Option<Vec<usize>> &amp; HashMap<String, i32> with sql lite</font></lang>\n",
    );

    let cues = parse_subtitles(raw);
    assert_eq!(cues.len(), 3);

    assert_eq!(
        cues[0].raw_text,
        "Return Vec<String> and Record<string, number>"
    );
    assert_eq!(
        cues[0].repaired_text,
        "Return Vec<String> and Record<string, number>"
    );

    assert_eq!(
        cues[1].raw_text,
        "Check a < b then compare \"x < y && z > w\" in 'type script' 'ok'"
    );
    assert_eq!(
        cues[1].repaired_text,
        "Check a < b then compare \"x < y && z > w\" in 'TypeScript' 'ok'"
    );

    assert_eq!(
        cues[2].raw_text,
        "Use Option<Vec<usize>> & HashMap<String, i32> with sql lite"
    );
    assert_eq!(
        cues[2].repaired_text,
        "Use Option<Vec<usize>> & HashMap<String, i32> with SQLite"
    );
}

#[test]
fn format_as_vtt_and_srt_round_trip_through_parse_subtitles() {
    let cues = vec![
        ParsedSubtitleCue {
            start_ms: 1_250,
            end_ms: 4_800,
            raw_text: "Use numb pie with Vec<String>.".to_string(),
            repaired_text: "Use NumPy with Vec<String>.".to_string(),
        },
        ParsedSubtitleCue {
            start_ms: 3_909_042,
            end_ms: 3_912_500,
            raw_text: "Fallback raw Record<string, number> when a < b".to_string(),
            repaired_text: String::new(),
        },
    ];

    let vtt = format_as_vtt(&cues);
    assert_eq!(
        vtt,
        concat!(
            "WEBVTT\n",
            "\n00:00:01.250 --> 00:00:04.800\n",
            "Use NumPy with Vec<String>.\n",
            "\n01:05:09.042 --> 01:05:12.500\n",
            "Fallback raw Record<string, number> when a < b\n",
        )
    );

    let expected_round_trip = vec![
        ParsedSubtitleCue {
            start_ms: 1_250,
            end_ms: 4_800,
            raw_text: "Use NumPy with Vec<String>.".to_string(),
            repaired_text: "Use NumPy with Vec<String>.".to_string(),
        },
        ParsedSubtitleCue {
            start_ms: 3_909_042,
            end_ms: 3_912_500,
            raw_text: "Fallback raw Record<string, number> when a < b".to_string(),
            repaired_text: "Fallback raw Record<string, number> when a < b".to_string(),
        },
    ];
    assert_eq!(parse_subtitles(&vtt), expected_round_trip);

    let srt = format_as_srt(&cues);
    assert_eq!(
        srt,
        concat!(
            "1\n00:00:01,250 --> 00:00:04,800\n",
            "Use NumPy with Vec<String>.\n",
            "\n2\n01:05:09,042 --> 01:05:12,500\n",
            "Fallback raw Record<string, number> when a < b\n",
        )
    );
    assert_eq!(parse_subtitles(&srt), expected_round_trip);

    assert_eq!(format_as_vtt(&[]), "WEBVTT\n");
    assert!(parse_subtitles(&format_as_vtt(&[])).is_empty());
    assert_eq!(format_as_srt(&[]), "");
    assert!(parse_subtitles(&format_as_srt(&[])).is_empty());
}

#[test]
fn dual_language_ingestion_ordering_and_idempotent_reingestion_preserve_sibling_track_and_fts() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);
    db.index_fts_entry("note", 10, 100, 1_500, "Pinned student bookmark")
        .unwrap();

    let en_initial = concat!(
        "WEBVTT\n\n",
        "00:08.000 --> 00:10.000\n",
        "Analyze tensors with numb pie.\n\n",
        "00:02.000 --> 00:04.000\n",
        "Configure post gres locally.\n",
    );
    let tr_track = concat!(
        "2\n",
        "00:00:09,000 --> 00:00:11,000\n",
        "Veritabani baglantisini test edin.\n\n",
        "1\n",
        "00:00:02,000 --> 00:00:04,000\n",
        "Merhaba kursa hos geldiniz.\n",
    );

    assert_eq!(
        ingest_lecture_subtitles(&db, 100, "en", en_initial).unwrap(),
        2
    );
    assert_eq!(
        ingest_lecture_subtitles(&db, 100, "tr", tr_track).unwrap(),
        2
    );

    let dual = get_dual_subtitles_from_db(&db, 100, "en", Some("tr")).unwrap();
    assert_eq!(dual.lecture_id, 100);
    assert_eq!(dual.primary_lang, "en");
    assert_eq!(dual.secondary_lang.as_deref(), Some("tr"));
    assert_eq!(
        dual.available_langs,
        vec!["en".to_string(), "tr".to_string()]
    );
    assert_eq!(
        dual.primary_cues
            .iter()
            .map(|cue| (
                cue.start_ms,
                cue.raw_text.as_str(),
                cue.repaired_text.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                2_000,
                "Configure post gres locally.",
                "Configure Postgres locally.",
            ),
            (
                8_000,
                "Analyze tensors with numb pie.",
                "Analyze tensors with NumPy.",
            ),
        ]
    );
    assert_eq!(
        dual.secondary_cues
            .iter()
            .map(|cue| (cue.start_ms, cue.repaired_text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (2_000, "Merhaba kursa hos geldiniz."),
            (9_000, "Veritabani baglantisini test edin."),
        ]
    );

    let single_only = get_dual_subtitles_from_db(&db, 100, "en", Some("   ")).unwrap();
    assert_eq!(single_only.secondary_lang, None);
    assert!(single_only.secondary_cues.is_empty());
    assert_eq!(
        single_only.available_langs,
        vec!["en".to_string(), "tr".to_string()]
    );

    let en_updated = concat!(
        "WEBVTT\n\n",
        "00:12.000 --> 00:14.500\n",
        "Embed web view 2 inside Tauri.\n\n",
        "00:01.000 --> 00:03.000\n",
        "Run cargo clip py before shipping.\n",
    );
    assert_eq!(
        ingest_lecture_subtitles(&db, 100, "en", en_updated).unwrap(),
        2
    );
    assert_eq!(
        ingest_lecture_subtitles(&db, 100, "en", en_updated).unwrap(),
        2
    );

    let after_reingest = get_dual_subtitles_from_db(&db, 100, "en", Some("tr")).unwrap();
    assert_eq!(
        after_reingest.available_langs,
        vec!["en".to_string(), "tr".to_string()]
    );
    assert_eq!(
        after_reingest
            .primary_cues
            .iter()
            .map(|cue| (cue.start_ms, cue.repaired_text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1_000, "Run cargo clippy before shipping."),
            (12_000, "Embed WebView2 inside Tauri."),
        ]
    );
    assert_eq!(
        after_reingest
            .secondary_cues
            .iter()
            .map(|cue| (cue.start_ms, cue.repaired_text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (2_000, "Merhaba kursa hos geldiniz."),
            (9_000, "Veritabani baglantisini test edin."),
        ]
    );

    assert!(db.search_fts("NumPy", 10).unwrap().is_empty());

    let webview_hits = db.search_fts("WebView2", 10).unwrap();
    assert_eq!(webview_hits.len(), 1);
    assert_eq!(webview_hits[0].source_type, "subtitle");
    assert_eq!(webview_hits[0].course_id, 10);
    assert_eq!(webview_hits[0].lecture_id, 100);
    assert_eq!(webview_hits[0].timestamp_ms, 12_000);

    let tr_hits = db.search_fts("Veritabani", 10).unwrap();
    assert_eq!(tr_hits.len(), 1);
    assert_eq!(tr_hits[0].source_type, "subtitle");
    assert_eq!(tr_hits[0].timestamp_ms, 9_000);

    let note_hits = db.search_fts("bookmark", 10).unwrap();
    assert_eq!(note_hits.len(), 1);
    assert_eq!(note_hits[0].source_type, "note");
    assert_eq!(note_hits[0].timestamp_ms, 1_500);
}

#[test]
fn subtitle_db_operations_reject_blank_languages_and_missing_lectures() {
    let db = Database::open_in_memory().unwrap();
    seed_lecture(&db, 10, 100);

    assert!(matches!(
        ingest_lecture_subtitles(&db, 100, "   ", "WEBVTT\n\n00:01.000 --> 00:02.000\nHi\n"),
        Err(AppError::InvalidInput(_))
    ));
    assert!(matches!(
        ingest_lecture_subtitles(&db, 999, "en", "WEBVTT\n\n00:01.000 --> 00:02.000\nHi\n"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        get_dual_subtitles_from_db(&db, 100, "  ", None),
        Err(AppError::InvalidInput(_))
    ));
}
