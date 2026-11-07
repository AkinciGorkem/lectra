use std::collections::HashSet;

use chrono::Utc;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

const TRIGRAM_WEIGHT: f64 = 0.6;
const LEVENSHTEIN_WEIGHT: f64 = 0.4;
const ANCHOR_MATCH_THRESHOLD: f64 = 0.45;
const MAX_CUE_WINDOW_SIZE: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteType {
    Note,
    Highlight,
    OcrCode,
}

impl NoteType {
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Highlight => "highlight",
            Self::OcrCode => "ocr_code",
        }
    }

    pub fn from_db_str(raw: &str) -> AppResult<Self> {
        match raw {
            "note" => Ok(Self::Note),
            "highlight" => Ok(Self::Highlight),
            "ocr_code" => Ok(Self::OcrCode),
            other => Err(AppError::InvalidInput(format!(
                "unsupported note type: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteDto {
    pub id: String,
    pub course_id: i64,
    pub lecture_id: i64,
    pub position_sec: i64,
    pub transcript_anchor_text: Option<String>,
    pub note_type: NoteType,
    pub markdown_body: String,
    pub screenshot_path: Option<String>,
    pub obsidian_rel_path: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteInputDto {
    pub id: Option<String>,
    pub lecture_id: i64,
    pub position_sec: i64,
    pub transcript_anchor_text: Option<String>,
    pub note_type: NoteType,
    pub markdown_body: String,
    pub screenshot_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteRealignmentEntry {
    pub note_id: String,
    pub old_position_sec: i64,
    pub new_position_sec: i64,
    pub similarity_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealignmentReportDto {
    pub lecture_id: i64,
    pub notes_checked: usize,
    pub realigned: Vec<NoteRealignmentEntry>,
}

#[must_use]
pub fn normalize_for_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;

    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        } else if ch.is_whitespace() {
            pending_space = true;
        }
    }

    out
}

fn ngram_jaccard_chars(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }

    let n = a.len().min(b.len()).min(3);
    if n == 0 {
        return 0.0;
    }

    let set_a: HashSet<&[char]> = a.windows(n).collect();
    let set_b: HashSet<&[char]> = b.windows(n).collect();
    let intersection = set_a.intersection(&set_b).count();
    let union = set_a.len() + set_b.len() - intersection;
    intersection as f64 / union as f64
}

#[must_use]
pub fn trigram_jaccard(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = normalize_for_match(a).chars().collect();
    let b_chars: Vec<char> = normalize_for_match(b).chars().collect();
    ngram_jaccard_chars(&a_chars, &b_chars)
}

fn normalized_levenshtein_chars(a: &[char], b: &[char]) -> f64 {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let m = short.len();
    let n = long.len();

    if n == 0 {
        return 1.0;
    }
    if m == 0 {
        return 0.0;
    }

    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0_usize; m + 1];

    for (i, &long_ch) in long.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &short_ch) in short.iter().enumerate() {
            let cost = usize::from(long_ch != short_ch);
            let deletion = prev[j + 1] + 1;
            let insertion = curr[j] + 1;
            let substitution = prev[j] + cost;
            curr[j + 1] = deletion.min(insertion).min(substitution);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    let distance = prev[m];
    (1.0 - (distance as f64 / n as f64)).clamp(0.0, 1.0)
}

#[must_use]
pub fn normalized_levenshtein_similarity(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = normalize_for_match(a).chars().collect();
    let b_chars: Vec<char> = normalize_for_match(b).chars().collect();
    normalized_levenshtein_chars(&a_chars, &b_chars)
}

fn combined_anchor_similarity_chars(anchor: &[char], candidate: &[char]) -> f64 {
    TRIGRAM_WEIGHT * ngram_jaccard_chars(anchor, candidate)
        + LEVENSHTEIN_WEIGHT * normalized_levenshtein_chars(anchor, candidate)
}

#[must_use]
pub fn combined_anchor_similarity(anchor: &str, candidate: &str) -> f64 {
    let anchor_chars: Vec<char> = normalize_for_match(anchor).chars().collect();
    let candidate_chars: Vec<char> = normalize_for_match(candidate).chars().collect();
    combined_anchor_similarity_chars(&anchor_chars, &candidate_chars)
}

#[must_use]
pub fn find_best_anchor_timestamp_sec(
    anchor_text: &str,
    cues: &[(i64, String)],
) -> Option<(i64, f64)> {
    let anchor_chars: Vec<char> = normalize_for_match(anchor_text).chars().collect();
    if anchor_chars.is_empty() || cues.is_empty() {
        return None;
    }

    let mut ordered: Vec<(i64, &str)> = cues
        .iter()
        .map(|(start_ms, text)| (*start_ms, text.as_str()))
        .collect();
    ordered.sort_by_key(|(start_ms, _)| *start_ms);

    let mut best: Option<(i64, f64)> = None;
    let mut combined = String::new();

    for window_size in 1..=MAX_CUE_WINDOW_SIZE {
        for window in ordered.windows(window_size) {
            combined.clear();
            for (idx, (_, text)) in window.iter().enumerate() {
                if idx > 0 {
                    combined.push(' ');
                }
                combined.push_str(text);
            }

            let candidate_chars: Vec<char> = normalize_for_match(&combined).chars().collect();
            if candidate_chars.is_empty() {
                continue;
            }

            let score = combined_anchor_similarity_chars(&anchor_chars, &candidate_chars);
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((window[0].0, score));
            }
        }
    }

    best.and_then(|(start_ms, score)| {
        (score >= ANCHOR_MATCH_THRESHOLD).then_some((start_ms.max(0) / 1000, score))
    })
}

fn require_lecture_course_id(tx: &Transaction<'_>, lecture_id: i64) -> AppResult<i64> {
    tx.query_row(
        "SELECT course_id FROM lectures WHERE id = ?1",
        params![lecture_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| AppError::NotFound(format!("lecture {lecture_id} not found")))
}

fn select_anchor_lang(tx: &Transaction<'_>, lecture_id: i64) -> AppResult<Option<String>> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT lang
         FROM subtitle_cues
         WHERE lecture_id = ?1
         ORDER BY lang ASC",
    )?;
    let langs = stmt
        .query_map(params![lecture_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    if langs.is_empty() {
        return Ok(None);
    }

    if let Some(exact_en) = langs.iter().find(|lang| lang.eq_ignore_ascii_case("en")) {
        return Ok(Some(exact_en.clone()));
    }

    if let Some(en_variant) = langs.iter().find(|lang| {
        let lower = lang.to_ascii_lowercase();
        lower.starts_with("en-") || lower.starts_with("en_")
    }) {
        return Ok(Some(en_variant.clone()));
    }

    Ok(langs.into_iter().next())
}

fn load_lecture_anchor_cues(
    tx: &Transaction<'_>,
    lecture_id: i64,
) -> AppResult<Vec<(i64, i64, String)>> {
    let Some(lang) = select_anchor_lang(tx, lecture_id)? else {
        return Ok(Vec::new());
    };

    let mut stmt = tx.prepare(
        "SELECT start_ms,
                end_ms,
                CASE WHEN TRIM(repaired_text) != '' THEN repaired_text ELSE raw_text END
         FROM subtitle_cues
         WHERE lecture_id = ?1 AND lang = ?2
         ORDER BY start_ms ASC, id ASC",
    )?;

    let rows = stmt.query_map(params![lecture_id, lang], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?;

    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn extract_active_cue_window(
    tx: &Transaction<'_>,
    lecture_id: i64,
    target_ms: i64,
) -> AppResult<Option<String>> {
    let cues = load_lecture_anchor_cues(tx, lecture_id)?;
    if cues.is_empty() {
        return Ok(None);
    }

    // Half-open [start_ms, end_ms) avoids pulling in the ending cue on shared cue boundaries.
    let active: Vec<&str> = cues
        .iter()
        .filter(|(start_ms, end_ms, text)| {
            !text.trim().is_empty()
                && ((*start_ms <= target_ms && target_ms < *end_ms)
                    || (*start_ms == target_ms && *end_ms == target_ms))
        })
        .map(|(_, _, text)| text.trim())
        .collect();

    if !active.is_empty() {
        return Ok(Some(active.join(" ")));
    }

    let nearest = cues
        .iter()
        .filter(|(_, _, text)| !text.trim().is_empty())
        .min_by_key(|(start_ms, end_ms, _)| {
            if target_ms < *start_ms {
                start_ms.saturating_sub(target_ms)
            } else if target_ms > *end_ms {
                target_ms.saturating_sub(*end_ms)
            } else {
                0
            }
        })
        .map(|(_, _, text)| text.trim().to_string());

    Ok(nearest)
}

fn format_note_fts_content(markdown_body: &str, transcript_anchor_text: Option<&str>) -> String {
    let body = markdown_body.trim();
    let anchor = transcript_anchor_text.map(str::trim).unwrap_or("");
    match (body.is_empty(), anchor.is_empty()) {
        (false, false) => format!("{body}\n{anchor}"),
        (false, true) => body.to_string(),
        (true, false) => anchor.to_string(),
        (true, true) => String::new(),
    }
}

fn rebuild_lecture_notes_fts(tx: &Transaction<'_>, lecture_id: i64) -> AppResult<()> {
    tx.execute(
        "DELETE FROM library_search_fts
         WHERE lecture_id = ?1
           AND source_type IN ('note', 'highlight', 'ocr_code')",
        params![lecture_id],
    )?;

    let entries: Vec<(String, i64, i64, String, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT note_type, course_id, position_sec, markdown_body, transcript_anchor_text
             FROM notes
             WHERE lecture_id = ?1
             ORDER BY position_sec ASC, updated_at DESC, id ASC",
        )?;
        let rows = stmt.query_map(params![lecture_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut insert_stmt = tx.prepare(
        "INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    for (note_type, course_id, position_sec, markdown_body, anchor) in entries {
        let content = format_note_fts_content(&markdown_body, anchor.as_deref());
        if content.is_empty() {
            continue;
        }
        insert_stmt.execute(params![
            note_type,
            course_id,
            lecture_id,
            position_sec.saturating_mul(1000),
            content,
        ])?;
    }

    Ok(())
}

fn trim_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn save_anchored_note_in_db(db: &Database, input: &NoteInputDto) -> AppResult<NoteDto> {
    if input.position_sec < 0 {
        return Err(AppError::InvalidInput(
            "note position_sec must be non-negative".to_string(),
        ));
    }

    let note_id = trim_optional(input.id.as_deref()).unwrap_or_else(|| Uuid::new_v4().to_string());
    let provided_anchor = trim_optional(input.transcript_anchor_text.as_deref());
    let screenshot_path = trim_optional(input.screenshot_path.as_deref());
    let updated_at = Utc::now().timestamp();

    db.with_tx(|tx| {
        let course_id = require_lecture_course_id(tx, input.lecture_id)?;

        let previous_lecture_id: Option<i64> = tx
            .query_row(
                "SELECT lecture_id FROM notes WHERE id = ?1",
                params![&note_id],
                |row| row.get(0),
            )
            .optional()?;

        let transcript_anchor_text = match provided_anchor {
            Some(anchor) => Some(anchor),
            None => extract_active_cue_window(
                tx,
                input.lecture_id,
                input.position_sec.saturating_mul(1000),
            )?,
        };

        let obsidian_rel_path: Option<String> = tx.query_row(
            "INSERT INTO notes (
                 id,
                 course_id,
                 lecture_id,
                 position_sec,
                 transcript_anchor_text,
                 note_type,
                 markdown_body,
                 screenshot_path,
                 updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 course_id = excluded.course_id,
                 lecture_id = excluded.lecture_id,
                 position_sec = excluded.position_sec,
                 transcript_anchor_text = excluded.transcript_anchor_text,
                 note_type = excluded.note_type,
                 markdown_body = excluded.markdown_body,
                 screenshot_path = excluded.screenshot_path,
                 updated_at = excluded.updated_at
             RETURNING obsidian_rel_path",
            params![
                &note_id,
                course_id,
                input.lecture_id,
                input.position_sec,
                &transcript_anchor_text,
                input.note_type.as_db_str(),
                &input.markdown_body,
                &screenshot_path,
                updated_at,
            ],
            |row| row.get(0),
        )?;

        rebuild_lecture_notes_fts(tx, input.lecture_id)?;
        if let Some(prev_lecture_id) = previous_lecture_id {
            if prev_lecture_id != input.lecture_id {
                rebuild_lecture_notes_fts(tx, prev_lecture_id)?;
            }
        }

        Ok(NoteDto {
            id: note_id,
            course_id,
            lecture_id: input.lecture_id,
            position_sec: input.position_sec,
            transcript_anchor_text,
            note_type: input.note_type,
            markdown_body: input.markdown_body.clone(),
            screenshot_path,
            obsidian_rel_path,
            updated_at,
        })
    })
}

pub fn realign_lecture_notes_in_db(
    db: &Database,
    lecture_id: i64,
) -> AppResult<RealignmentReportDto> {
    let updated_at = Utc::now().timestamp();

    db.with_tx(|tx| {
        require_lecture_course_id(tx, lecture_id)?;

        let anchored_notes: Vec<(String, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, position_sec, transcript_anchor_text
                 FROM notes
                 WHERE lecture_id = ?1
                   AND transcript_anchor_text IS NOT NULL
                   AND TRIM(transcript_anchor_text) != ''
                 ORDER BY position_sec ASC, updated_at DESC, id ASC",
            )?;
            let rows = stmt.query_map(params![lecture_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let notes_checked = anchored_notes.len();
        if anchored_notes.is_empty() {
            return Ok(RealignmentReportDto {
                lecture_id,
                notes_checked,
                realigned: Vec::new(),
            });
        }

        let cues: Vec<(i64, String)> = load_lecture_anchor_cues(tx, lecture_id)?
            .into_iter()
            .map(|(start_ms, _, text)| (start_ms, text))
            .collect();

        if cues.is_empty() {
            return Ok(RealignmentReportDto {
                lecture_id,
                notes_checked,
                realigned: Vec::new(),
            });
        }

        let mut realigned = Vec::new();
        {
            let mut update_stmt = tx.prepare(
                "UPDATE notes
                 SET position_sec = ?1, updated_at = ?2
                 WHERE id = ?3",
            )?;

            for (note_id, old_position_sec, anchor_text) in anchored_notes {
                let Some((new_position_sec, similarity_score)) =
                    find_best_anchor_timestamp_sec(&anchor_text, &cues)
                else {
                    continue;
                };

                if new_position_sec != old_position_sec {
                    update_stmt.execute(params![new_position_sec, updated_at, &note_id])?;
                    realigned.push(NoteRealignmentEntry {
                        note_id,
                        old_position_sec,
                        new_position_sec,
                        similarity_score,
                    });
                }
            }
        }

        if !realigned.is_empty() {
            rebuild_lecture_notes_fts(tx, lecture_id)?;
        }

        Ok(RealignmentReportDto {
            lecture_id,
            notes_checked,
            realigned,
        })
    })
}

pub fn list_lecture_notes_from_db(db: &Database, lecture_id: i64) -> AppResult<Vec<NoteDto>> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id,
                    course_id,
                    lecture_id,
                    position_sec,
                    transcript_anchor_text,
                    note_type,
                    markdown_body,
                    screenshot_path,
                    obsidian_rel_path,
                    updated_at
             FROM notes
             WHERE lecture_id = ?1
             ORDER BY position_sec ASC, updated_at DESC, id ASC",
        )?;

        let mut notes = Vec::new();
        let mut rows = stmt.query(params![lecture_id])?;
        while let Some(row) = rows.next()? {
            let note_type_raw: String = row.get(5)?;
            notes.push(NoteDto {
                id: row.get(0)?,
                course_id: row.get(1)?,
                lecture_id: row.get(2)?,
                position_sec: row.get(3)?,
                transcript_anchor_text: row.get(4)?,
                note_type: NoteType::from_db_str(&note_type_raw)?,
                markdown_body: row.get(6)?,
                screenshot_path: row.get(7)?,
                obsidian_rel_path: row.get(8)?,
                updated_at: row.get(9)?,
            });
        }

        Ok(notes)
    })
}

#[tauri::command]
pub async fn save_anchored_note(
    state: tauri::State<'_, AppState>,
    input: NoteInputDto,
) -> AppResult<NoteDto> {
    save_anchored_note_in_db(&state.db, &input)
}

#[tauri::command]
pub async fn realign_lecture_notes(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
) -> AppResult<RealignmentReportDto> {
    realign_lecture_notes_in_db(&state.db, lecture_id)
}

#[tauri::command]
pub async fn list_lecture_notes(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
) -> AppResult<Vec<NoteDto>> {
    list_lecture_notes_from_db(&state.db, lecture_id)
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn save_auto_anchor_list_and_realign_smoke() {
        let db = Database::open_in_memory().unwrap();
        seed_lecture(&db, 10, 100);

        let initial_vtt = "WEBVTT\n\n00:05.000 --> 00:09.000\nRust ownership prevents dangling pointers.\n\n00:09.000 --> 00:13.000\nBorrowing enforces aliasing XOR mutability.\n";
        ingest_lecture_subtitles(&db, 100, "en", initial_vtt).unwrap();

        let saved = save_anchored_note_in_db(
            &db,
            &NoteInputDto {
                id: None,
                lecture_id: 100,
                position_sec: 10,
                transcript_anchor_text: None,
                note_type: NoteType::Highlight,
                markdown_body: "Key borrow checker invariant".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        assert_eq!(saved.course_id, 10);
        assert_eq!(saved.note_type, NoteType::Highlight);
        assert_eq!(
            saved.transcript_anchor_text.as_deref(),
            Some("Borrowing enforces aliasing XOR mutability.")
        );

        let hits = db.search_fts("invariant", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source_type, "highlight");
        assert_eq!(hits[0].timestamp_ms, 10_000);

        let shifted_vtt = "WEBVTT\n\n00:25.000 --> 00:29.000\nRust ownership prevents dangling pointers.\n\n00:29.000 --> 00:33.000\nBorrowing enforces aliasing XOR mutability.\n";
        ingest_lecture_subtitles(&db, 100, "en", shifted_vtt).unwrap();

        let report = realign_lecture_notes_in_db(&db, 100).unwrap();
        assert_eq!(report.notes_checked, 1);
        assert_eq!(report.realigned.len(), 1);
        assert_eq!(report.realigned[0].note_id, saved.id);
        assert_eq!(report.realigned[0].old_position_sec, 10);
        assert_eq!(report.realigned[0].new_position_sec, 29);
        assert!(report.realigned[0].similarity_score >= 0.99);

        let listed = list_lecture_notes_from_db(&db, 100).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].position_sec, 29);

        let updated_hits = db.search_fts("invariant", 10).unwrap();
        assert_eq!(updated_hits.len(), 1);
        assert_eq!(updated_hits[0].timestamp_ms, 29_000);
    }
}
