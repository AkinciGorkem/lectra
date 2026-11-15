use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::notes_obsidian::NoteType;
use crate::state::AppState;

const ANKI_MODEL_ID: i64 = 1_700_000_000_001;
const ANKI_DECK_BASE_ID: i64 = 1_700_000_100_000;
const ANKI_FIELD_SEPARATOR: char = '\x1f';

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnkiExportReportDto {
    pub course_id: i64,
    pub cards_exported: usize,
    pub tsv_path: String,
    pub apkg_path: String,
}

#[derive(Debug, Clone)]
struct ExportableCard {
    note_id: String,
    lecture_id: i64,
    lecture_title: String,
    position_sec: i64,
    note_type: NoteType,
    transcript_anchor_text: Option<String>,
    markdown_body: String,
    updated_at: i64,
}

#[derive(Debug, Clone)]
struct RenderedCard {
    guid: String,
    front: String,
    back: String,
    tags: String,
    updated_at: i64,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn format_position_hms(position_sec: i64) -> String {
    let clamped = position_sec.max(0);
    let hours = clamped / 3600;
    let minutes = (clamped % 3600) / 60;
    let seconds = clamped % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn note_type_label(note_type: NoteType) -> &'static str {
    match note_type {
        NoteType::Note => "Note",
        NoteType::Highlight => "Highlight",
        NoteType::OcrCode => "Code OCR",
    }
}

fn render_card(course_id: i64, item: &ExportableCard) -> RenderedCard {
    let ts = format_position_hms(item.position_sec);
    let anchor = item
        .transcript_anchor_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let front = match anchor {
        Some(text) => format!("{} [{ts}] — {text}", item.lecture_title),
        None => format!(
            "{} [{ts}] ({})",
            item.lecture_title,
            note_type_label(item.note_type)
        ),
    };

    let body = item.markdown_body.trim();
    let back = if !body.is_empty() {
        body.to_string()
    } else {
        anchor.unwrap_or("").to_string()
    };

    let tags = format!(
        "lectra course_{course_id} lecture_{} {}",
        item.lecture_id,
        item.note_type.as_db_str()
    );

    RenderedCard {
        guid: item.note_id.clone(),
        front,
        back,
        tags,
        updated_at: item.updated_at,
    }
}

fn escape_tsv_field(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .replace('\n', "<br>")
}

fn render_tsv(cards: &[RenderedCard]) -> String {
    let mut out = String::new();
    for card in cards {
        out.push_str(&escape_tsv_field(&card.front));
        out.push('\t');
        out.push_str(&escape_tsv_field(&card.back));
        out.push('\t');
        out.push_str(&escape_tsv_field(&card.tags));
        out.push('\n');
    }
    out
}

fn field_checksum(sort_field: &str) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(sort_field.as_bytes());
    let digest = hasher.finalize();
    let prefix = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    i64::from(prefix)
}

fn load_course_cards(db: &Database, course_id: i64) -> AppResult<(String, Vec<ExportableCard>)> {
    if course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {course_id}"
        )));
    }

    db.with_conn(|conn| {
        let course_title: Option<String> = conn
            .query_row(
                "SELECT title FROM courses WHERE id = ?1 LIMIT 1",
                params![course_id],
                |row| row.get(0),
            )
            .optional()?;

        let Some(course_title) = course_title else {
            return Err(AppError::NotFound(format!("course {course_id} not found")));
        };

        let mut stmt = conn.prepare(
            "SELECT n.id,
                    n.lecture_id,
                    l.title,
                    n.position_sec,
                    n.note_type,
                    n.transcript_anchor_text,
                    n.markdown_body,
                    n.updated_at
             FROM notes n
             INNER JOIN lectures l ON l.id = n.lecture_id
             WHERE n.course_id = ?1
               AND n.note_type IN ('note', 'highlight', 'ocr_code')
             ORDER BY l.object_index ASC, n.position_sec ASC, n.updated_at DESC, n.id ASC",
        )?;

        let mut cards = Vec::new();
        let mut rows = stmt.query(params![course_id])?;
        while let Some(row) = rows.next()? {
            let note_type_raw: String = row.get(4)?;
            cards.push(ExportableCard {
                note_id: row.get(0)?,
                lecture_id: row.get(1)?,
                lecture_title: row.get(2)?,
                position_sec: row.get(3)?,
                note_type: NoteType::from_db_str(&note_type_raw)?,
                transcript_anchor_text: row.get(5)?,
                markdown_body: row.get(6)?,
                updated_at: row.get(7)?,
            });
        }

        Ok((course_title, cards))
    })
}

fn build_anki_collection_bytes(
    course_id: i64,
    course_title: &str,
    cards: &[RenderedCard],
) -> AppResult<Vec<u8>> {
    let temp_db_path =
        std::env::temp_dir().join(format!("lectra-anki-{course_id}-{}.anki2", Uuid::new_v4()));
    let _cleanup = TempFileGuard(temp_db_path.clone());

    let now_sec = Utc::now().timestamp();
    let now_ms = Utc::now().timestamp_millis();
    let deck_id = ANKI_DECK_BASE_ID.saturating_add(course_id);
    let deck_name = format!("Lectra::{course_title}");

    let models_json = serde_json::json!({
        ANKI_MODEL_ID.to_string(): {
            "id": ANKI_MODEL_ID,
            "name": "Lectra Basic",
            "type": 0,
            "mod": now_sec,
            "usn": -1,
            "sortf": 0,
            "did": deck_id,
            "tmpls": [
                {
                    "name": "Card 1",
                    "ord": 0,
                    "qfmt": "{{Front}}",
                    "afmt": "{{FrontSide}}<hr id=answer>{{Back}}",
                    "bqfmt": "",
                    "bafmt": "",
                    "did": null
                }
            ],
            "flds": [
                {"name": "Front", "ord": 0, "sticky": false, "rtl": false, "font": "Arial", "size": 18, "media": []},
                {"name": "Back", "ord": 1, "sticky": false, "rtl": false, "font": "Arial", "size": 16, "media": []}
            ],
            "css": ".card { font-family: sans-serif; font-size: 16px; text-align: left; }",
            "latexPre": "",
            "latexPost": "",
            "tags": [],
            "vers": []
        }
    })
    .to_string();

    let decks_json = serde_json::json!({
        "1": {
            "id": 1,
            "name": "Default",
            "mod": now_sec,
            "usn": -1,
            "lrnToday": [0, 0],
            "revToday": [0, 0],
            "newToday": [0, 0],
            "timeToday": [0, 0],
            "collapsed": false,
            "browserCollapsed": false,
            "desc": "",
            "dyn": 0,
            "conf": 1
        },
        deck_id.to_string(): {
            "id": deck_id,
            "name": deck_name,
            "mod": now_sec,
            "usn": -1,
            "lrnToday": [0, 0],
            "revToday": [0, 0],
            "newToday": [0, 0],
            "timeToday": [0, 0],
            "collapsed": false,
            "browserCollapsed": false,
            "desc": "Exported from Lectra",
            "dyn": 0,
            "conf": 1
        }
    })
    .to_string();

    let conf_json = serde_json::json!({
        "activeDecks": [1, deck_id],
        "curDeck": deck_id,
        "newSpread": 0,
        "collapseTime": 1200,
        "timeLim": 0,
        "estTimes": true,
        "dueCounts": true,
        "curModel": ANKI_MODEL_ID.to_string(),
        "nextPos": cards.len() + 1,
        "sortType": "noteFld",
        "sortBackwards": false,
        "addToCur": true
    })
    .to_string();

    let dconf_json = serde_json::json!({
        "1": {
            "id": 1,
            "name": "Default",
            "mod": 0,
            "usn": 0,
            "maxTaken": 60,
            "autoplay": true,
            "timer": 0,
            "replayq": true,
            "new": {"bury": false, "delays": [1, 10], "initialFactor": 2500, "ints": [1, 4, 0], "order": 1, "perDay": 20},
            "rev": {"bury": false, "ease4": 1.3, "ivlFct": 1.0, "maxIvl": 36500, "perDay": 200, "hardFactor": 1.2},
            "lapse": {"delays": [10], "leechAction": 1, "leechFails": 8, "minInt": 1, "mult": 0.0}
        }
    })
    .to_string();

    {
        let mut conn = Connection::open(&temp_db_path)?;
        conn.execute_batch(
            "CREATE TABLE col (
                id integer primary key,
                crt integer not null,
                mod integer not null,
                scm integer not null,
                ver integer not null,
                dty integer not null,
                usn integer not null,
                ls integer not null,
                conf text not null,
                models text not null,
                decks text not null,
                dconf text not null,
                tags text not null
            );
            CREATE TABLE notes (
                id integer primary key,
                guid text not null,
                mid integer not null,
                mod integer not null,
                usn integer not null,
                tags text not null,
                flds text not null,
                sfld integer not null,
                csum integer not null,
                flags integer not null,
                data text not null
            );
            CREATE TABLE cards (
                id integer primary key,
                nid integer not null,
                did integer not null,
                ord integer not null,
                mod integer not null,
                usn integer not null,
                type integer not null,
                queue integer not null,
                due integer not null,
                ivl integer not null,
                factor integer not null,
                reps integer not null,
                lapses integer not null,
                left integer not null,
                odue integer not null,
                odid integer not null,
                flags integer not null,
                data text not null
            );
            CREATE TABLE revlog (
                id integer primary key,
                cid integer not null,
                usn integer not null,
                ease integer not null,
                ivl integer not null,
                lastIvl integer not null,
                factor integer not null,
                time integer not null,
                type integer not null
            );
            CREATE TABLE graves (
                usn integer not null,
                oid integer not null,
                type integer not null
            );
            CREATE INDEX ix_notes_usn ON notes (usn);
            CREATE INDEX ix_cards_usn ON cards (usn);
            CREATE INDEX ix_revlog_usn ON revlog (usn);
            CREATE INDEX ix_cards_nid ON cards (nid);
            CREATE INDEX ix_cards_sched ON cards (did, queue, due);
            CREATE INDEX ix_revlog_cid ON revlog (cid);
            CREATE INDEX ix_notes_csum ON notes (csum);",
        )?;

        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO col (id, crt, mod, scm, ver, dty, usn, ls, conf, models, decks, dconf, tags)
             VALUES (1, ?1, ?2, ?3, 11, 0, 0, 0, ?4, ?5, ?6, ?7, '{}')",
            params![
                now_sec,
                now_ms,
                now_ms,
                &conf_json,
                &models_json,
                &decks_json,
                &dconf_json,
            ],
        )?;

        {
            let mut note_stmt = tx.prepare(
                "INSERT INTO notes (id, guid, mid, mod, usn, tags, flds, sfld, csum, flags, data)
                 VALUES (?1, ?2, ?3, ?4, -1, ?5, ?6, ?7, ?8, 0, '')",
            )?;
            let mut card_stmt = tx.prepare(
                "INSERT INTO cards (
                     id, nid, did, ord, mod, usn, type, queue, due,
                     ivl, factor, reps, lapses, left, odue, odid, flags, data
                 ) VALUES (?1, ?2, ?3, 0, ?4, -1, 0, 0, ?5, 0, 0, 0, 0, 0, 0, 0, 0, '')",
            )?;

            for (idx, card) in cards.iter().enumerate() {
                let offset = i64::try_from(idx).unwrap_or(0);
                let note_row_id = now_ms.saturating_add(offset);
                let card_row_id = now_ms.saturating_add(1_000_000).saturating_add(offset);
                let flds = format!("{}{ANKI_FIELD_SEPARATOR}{}", card.front, card.back);
                let padded_tags = format!(" {} ", card.tags);
                let csum = field_checksum(&card.front);
                let due = offset + 1;

                note_stmt.execute(params![
                    note_row_id,
                    &card.guid,
                    ANKI_MODEL_ID,
                    card.updated_at,
                    &padded_tags,
                    &flds,
                    &card.front,
                    csum,
                ])?;

                card_stmt.execute(params![
                    card_row_id,
                    note_row_id,
                    deck_id,
                    card.updated_at,
                    due,
                ])?;
            }
        }

        tx.commit()?;
    }

    Ok(fs::read(&temp_db_path)?)
}

fn write_apkg_archive(apkg_path: &Path, collection_bytes: &[u8]) -> AppResult<()> {
    let file = File::create(apkg_path)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    writer
        .start_file("collection.anki2", options)
        .map_err(|err| AppError::Io(std::io::Error::other(format!("zip write error: {err}"))))?;
    writer.write_all(collection_bytes)?;

    writer
        .start_file("media", options)
        .map_err(|err| AppError::Io(std::io::Error::other(format!("zip write error: {err}"))))?;
    writer.write_all(b"{}")?;

    writer
        .finish()
        .map_err(|err| AppError::Io(std::io::Error::other(format!("zip finish error: {err}"))))?;
    Ok(())
}

pub fn export_flashcards_anki_in_db(
    db: &Database,
    export_dir: &Path,
    course_id: i64,
) -> AppResult<AnkiExportReportDto> {
    let (course_title, raw_cards) = load_course_cards(db, course_id)?;
    let rendered: Vec<RenderedCard> = raw_cards
        .iter()
        .map(|card| render_card(course_id, card))
        .collect();

    fs::create_dir_all(export_dir)?;

    let tsv_path = export_dir.join(format!("lectra_course_{course_id}.tsv"));
    let apkg_path = export_dir.join(format!("lectra_course_{course_id}.apkg"));

    fs::write(&tsv_path, render_tsv(&rendered))?;

    let collection_bytes = build_anki_collection_bytes(course_id, &course_title, &rendered)?;
    write_apkg_archive(&apkg_path, &collection_bytes)?;

    Ok(AnkiExportReportDto {
        course_id,
        cards_exported: rendered.len(),
        tsv_path: tsv_path.to_string_lossy().into_owned(),
        apkg_path: apkg_path.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub async fn export_flashcards_anki(
    state: tauri::State<'_, AppState>,
    course_id: i64,
) -> AppResult<AnkiExportReportDto> {
    let export_dir = state.data_dir.join("exports");
    export_flashcards_anki_in_db(&state.db, &export_dir, course_id)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use zip::ZipArchive;

    use super::*;
    use crate::notes_obsidian::{save_anchored_note_in_db, NoteInputDto};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lectra-anki-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_course_with_lectures(db: &Database, course_id: i64) {
        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Test', 'personal', 'www', 'lectra-test')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title)
                 VALUES (?1, 'acc-1', 'Rust Systems Programming')",
                params![course_id],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (10, ?1, 'acc-1', 1, 'Ownership')",
                params![course_id],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type)
                 VALUES (101, 10, ?1, 'acc-1', 1, 'Borrow Checker Basics', 'Video')",
                params![course_id],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type)
                 VALUES (102, 10, ?1, 'acc-1', 2, 'Lifetimes in Practice', 'Video')",
                params![course_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn exports_valid_tsv_and_apkg_sqlite_collection_with_expected_row_counts() {
        let tmp = TempDirGuard::new("export");
        let db = Database::open_in_memory().unwrap();
        seed_course_with_lectures(&db, 42);

        save_anchored_note_in_db(
            &db,
            &NoteInputDto {
                id: Some("note-1".to_string()),
                lecture_id: 101,
                position_sec: 75,
                transcript_anchor_text: Some("Aliasing\tXOR\nmutability".to_string()),
                note_type: NoteType::Note,
                markdown_body: "Line one\nLine two\tindented".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        save_anchored_note_in_db(
            &db,
            &NoteInputDto {
                id: Some("note-2".to_string()),
                lecture_id: 101,
                position_sec: 140,
                transcript_anchor_text: Some("Non-lexical lifetimes".to_string()),
                note_type: NoteType::Highlight,
                markdown_body: "References end at last use".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        save_anchored_note_in_db(
            &db,
            &NoteInputDto {
                id: Some("note-3".to_string()),
                lecture_id: 102,
                position_sec: 30,
                transcript_anchor_text: None,
                note_type: NoteType::OcrCode,
                markdown_body: "```rust\nfn longest<'a>(x: &'a str) -> &'a str { x }\n```"
                    .to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        let report = export_flashcards_anki_in_db(&db, tmp.path(), 42).unwrap();
        assert_eq!(report.course_id, 42);
        assert_eq!(report.cards_exported, 3);

        let tsv_content = fs::read_to_string(&report.tsv_path).unwrap();
        let tsv_lines: Vec<&str> = tsv_content.lines().collect();
        assert_eq!(tsv_lines.len(), 3);
        for line in &tsv_lines {
            assert_eq!(line.split('\t').count(), 3);
        }
        assert!(tsv_lines[0].contains("Borrow Checker Basics [01:15]"));
        assert!(tsv_lines[0].contains("Line one<br>Line two    indented"));
        assert!(tsv_lines[0].contains("lectra course_42 lecture_101 note"));
        assert!(tsv_lines[2].contains("Lifetimes in Practice [00:30] (Code OCR)"));
        assert!(tsv_lines[2].contains("ocr_code"));

        let apkg_file = File::open(&report.apkg_path).unwrap();
        let mut archive = ZipArchive::new(apkg_file).unwrap();

        {
            let mut media_entry = archive.by_name("media").unwrap();
            let mut media_json = String::new();
            media_entry.read_to_string(&mut media_json).unwrap();
            assert_eq!(media_json, "{}");
        }

        let extracted_db = tmp.path().join("extracted_collection.anki2");
        {
            let mut col_entry = archive.by_name("collection.anki2").unwrap();
            let mut col_bytes = Vec::new();
            col_entry.read_to_end(&mut col_bytes).unwrap();
            fs::write(&extracted_db, col_bytes).unwrap();
        }

        let anki_conn = Connection::open(&extracted_db).unwrap();
        let col_count: i64 = anki_conn
            .query_row("SELECT COUNT(*) FROM col", [], |row| row.get(0))
            .unwrap();
        let notes_count: i64 = anki_conn
            .query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))
            .unwrap();
        let cards_count: i64 = anki_conn
            .query_row("SELECT COUNT(*) FROM cards", [], |row| row.get(0))
            .unwrap();
        let revlog_count: i64 = anki_conn
            .query_row("SELECT COUNT(*) FROM revlog", [], |row| row.get(0))
            .unwrap();
        let graves_count: i64 = anki_conn
            .query_row("SELECT COUNT(*) FROM graves", [], |row| row.get(0))
            .unwrap();

        assert_eq!(col_count, 1);
        assert_eq!(notes_count, 3);
        assert_eq!(cards_count, 3);
        assert_eq!(revlog_count, 0);
        assert_eq!(graves_count, 0);
    }
}
