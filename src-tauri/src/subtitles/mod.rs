use std::collections::HashSet;
use std::fmt::Write as _;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::search_ai::{encode_embedding, StaticEmbeddingModel};
use crate::state::AppState;

const SUBTITLE_FTS_SOURCE: &str = "subtitle";
const MIN_SYNC_SCALE: f64 = 0.5;
const MAX_SYNC_SCALE: f64 = 2.0;

const TECHNICAL_GLOSSARY: &[(&[&str], &str)] = &[
    (&["cargo", "clip", "py"], "cargo clippy"),
    (&["web", "view", "2"], "WebView2"),
    (&["numb", "pie"], "NumPy"),
    (&["jupiter", "notebook"], "Jupyter Notebook"),
    (&["use", "effect"], "useEffect"),
    (&["post", "gres"], "Postgres"),
    (&["type", "script"], "TypeScript"),
    (&["svelte", "runes"], "Svelte runes"),
    (&["sql", "lite"], "SQLite"),
    (&["java", "script"], "JavaScript"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleCueDto {
    pub id: i64,
    pub lecture_id: i64,
    pub lang: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub raw_text: String,
    pub repaired_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSubtitleCue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub raw_text: String,
    pub repaired_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualSubtitlesDto {
    pub lecture_id: i64,
    pub primary_lang: String,
    pub secondary_lang: Option<String>,
    pub primary_cues: Vec<SubtitleCueDto>,
    pub secondary_cues: Vec<SubtitleCueDto>,
    pub available_langs: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoPointAnchorDto {
    pub first_original_ms: i64,
    pub first_target_ms: i64,
    pub second_original_ms: i64,
    pub second_target_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleSyncResultDto {
    pub lecture_id: i64,
    pub lang: String,
    pub cues_updated: usize,
    pub scale: f64,
    pub offset_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearTimeTransform {
    pub scale: f64,
    pub offset_ms: f64,
}

impl LinearTimeTransform {
    pub fn from_two_point_anchor(anchor: TwoPointAnchorDto) -> AppResult<Self> {
        if anchor.first_original_ms < 0
            || anchor.first_target_ms < 0
            || anchor.second_original_ms < 0
            || anchor.second_target_ms < 0
        {
            return Err(AppError::InvalidInput(
                "subtitle sync anchor timestamps must be non-negative".to_string(),
            ));
        }

        let original_delta = anchor.second_original_ms - anchor.first_original_ms;
        if original_delta == 0 {
            return Err(AppError::InvalidInput(
                "subtitle sync original anchor timestamps must be distinct".to_string(),
            ));
        }

        let target_delta = anchor.second_target_ms - anchor.first_target_ms;
        if target_delta == 0 {
            return Err(AppError::InvalidInput(
                "subtitle sync target anchor timestamps must be distinct".to_string(),
            ));
        }

        let scale = target_delta as f64 / original_delta as f64;
        if !(MIN_SYNC_SCALE..=MAX_SYNC_SCALE).contains(&scale) {
            return Err(AppError::InvalidInput(format!(
                "subtitle sync scale {scale} is outside valid bounds ({MIN_SYNC_SCALE}..={MAX_SYNC_SCALE})"
            )));
        }

        let raw_offset = anchor.first_target_ms as f64 - scale * (anchor.first_original_ms as f64);
        let offset_ms = if raw_offset == 0.0 { 0.0 } else { raw_offset };

        Ok(Self { scale, offset_ms })
    }

    #[must_use]
    pub fn apply(&self, start_ms: i64, end_ms: i64) -> (i64, i64) {
        let map_time = |t: i64| (self.scale * (t as f64) + self.offset_ms).round() as i64;
        let new_start = map_time(start_ms).max(0);
        let new_end = map_time(end_ms).max(new_start);
        (new_start, new_end)
    }
}

#[derive(Clone, Copy)]
struct WordSpan {
    start: usize,
    end: usize,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn scan_word_spans(text: &str) -> Vec<WordSpan> {
    let mut spans = Vec::new();
    let mut current_start: Option<usize> = None;

    for (idx, ch) in text.char_indices() {
        if is_word_char(ch) {
            if current_start.is_none() {
                current_start = Some(idx);
            }
        } else if let Some(start) = current_start.take() {
            spans.push(WordSpan { start, end: idx });
        }
    }

    if let Some(start) = current_start {
        spans.push(WordSpan {
            start,
            end: text.len(),
        });
    }

    spans
}

fn match_glossary_at(text: &str, words: &[WordSpan], idx: usize) -> Option<(usize, &'static str)> {
    'entry: for &(pattern, replacement) in TECHNICAL_GLOSSARY {
        let len = pattern.len();
        if idx + len > words.len() {
            continue;
        }

        for (offset, expected) in pattern.iter().enumerate() {
            let span = words[idx + offset];
            if !text[span.start..span.end].eq_ignore_ascii_case(expected) {
                continue 'entry;
            }
            if offset + 1 < len {
                let next = words[idx + offset + 1];
                let gap = &text[span.end..next.start];
                if gap.is_empty() || !gap.chars().all(char::is_whitespace) {
                    continue 'entry;
                }
            }
        }

        return Some((len, replacement));
    }

    None
}

#[must_use]
pub fn repair_technical_glossary(text: &str) -> String {
    let words = scan_word_spans(text);
    if words.is_empty() {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut idx = 0;

    while idx < words.len() {
        if let Some((matched_words, replacement)) = match_glossary_at(text, &words, idx) {
            let match_start = words[idx].start;
            let match_end = words[idx + matched_words - 1].end;
            out.push_str(&text[cursor..match_start]);
            out.push_str(replacement);
            cursor = match_end;
            idx += matched_words;
        } else {
            idx += 1;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

fn parse_ascii_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn parse_timestamp_ms(token: &str) -> Option<i64> {
    let mut parts = token.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let (hours, minutes, sec_and_frac) = match (parts.next(), parts.next()) {
        (None, None) => (0_u64, parse_ascii_u64(first)?, second),
        (Some(third), None) => {
            let mins = parse_ascii_u64(second)?;
            if mins >= 60 {
                return None;
            }
            (parse_ascii_u64(first)?, mins, third)
        }
        _ => return None,
    };

    let (sec_str, frac_str) = match sec_and_frac.find(['.', ',']) {
        Some(sep) => (&sec_and_frac[..sep], Some(&sec_and_frac[sep + 1..])),
        None => (sec_and_frac, None),
    };

    let seconds = parse_ascii_u64(sec_str)?;
    if seconds >= 60 {
        return None;
    }

    let millis = match frac_str {
        None => 0_u64,
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match frac.len() {
                1 => parse_ascii_u64(frac)? * 100,
                2 => parse_ascii_u64(frac)? * 10,
                _ => parse_ascii_u64(&frac[..3])?,
            }
        }
    };

    let total_ms = hours
        .checked_mul(3_600_000)?
        .checked_add(minutes.checked_mul(60_000)?)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(millis)?;

    i64::try_from(total_ms).ok()
}

fn parse_timing_line(line: &str) -> Option<(i64, i64)> {
    let (start_part, rest) = line.split_once("-->")?;
    let start_ms = parse_timestamp_ms(start_part.trim())?;
    let end_token = rest.split_whitespace().next()?;
    let end_ms = parse_timestamp_ms(end_token)?;
    Some((start_ms, end_ms.max(start_ms)))
}

fn matches_block_keyword(line: &str, keyword: &str) -> bool {
    let Some(rest) = line.strip_prefix(keyword) else {
        return false;
    };
    rest.is_empty() || rest.starts_with(char::is_whitespace)
}

fn is_skipped_vtt_block(first_line: &str) -> bool {
    matches_block_keyword(first_line, "NOTE")
        || matches_block_keyword(first_line, "STYLE")
        || matches_block_keyword(first_line, "REGION")
}

const INLINE_CUE_TAGS: &[&str] = &[
    "i", "b", "u", "c", "v", "lang", "ruby", "rt", "font", "br", "span", "p", "em", "strong", "s",
    "sub", "sup",
];

const HTML_ENTITIES: &[(&str, &str)] = &[
    ("&amp;", "&"),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&quot;", "\""),
    ("&apos;", "'"),
    ("&#39;", "'"),
    ("&nbsp;", " "),
    ("&lrm;", ""),
    ("&rlm;", ""),
];

fn classify_inline_tag(inside: &str) -> Option<bool> {
    if inside.contains('<') {
        return None;
    }
    let trimmed = inside.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(['.', ',']) && parse_timestamp_ms(trimmed).is_some() {
        return Some(false);
    }

    let body = trimmed.strip_prefix('/').unwrap_or(trimmed).trim_start();
    let name_len = body.bytes().take_while(u8::is_ascii_alphabetic).count();
    if name_len == 0 {
        return None;
    }

    let name = &body[..name_len];
    let tail = &body[name_len..];
    let valid_delimiter = tail.is_empty()
        || tail.starts_with(|c: char| c.is_whitespace() || matches!(c, '.' | '/' | ':'));
    if !valid_delimiter {
        return None;
    }

    INLINE_CUE_TAGS
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(name))
        .then(|| name.eq_ignore_ascii_case("br"))
}

fn strip_inline_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;

    while let Some(rel_lt) = text[cursor..].find('<') {
        let lt = cursor + rel_lt;
        out.push_str(&text[cursor..lt]);

        if let Some(rel_gt) = text[lt + 1..].find('>') {
            let gt = lt + 1 + rel_gt;
            let inside = &text[lt + 1..gt];
            if let Some(is_line_break) = classify_inline_tag(inside) {
                if is_line_break {
                    out.push(' ');
                }
                cursor = gt + 1;
                continue;
            }
        }

        out.push('<');
        cursor = lt + 1;
    }

    out.push_str(&text[cursor..]);
    out
}

fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;

    while let Some(rel_amp) = text[cursor..].find('&') {
        let amp = cursor + rel_amp;
        out.push_str(&text[cursor..amp]);
        let rest = &text[amp..];

        if let Some(&(entity, replacement)) = HTML_ENTITIES
            .iter()
            .find(|&&(entity, _)| rest.starts_with(entity))
        {
            out.push_str(replacement);
            cursor = amp + entity.len();
        } else {
            out.push('&');
            cursor = amp + 1;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

fn normalize_cue_text(lines: &[&str]) -> String {
    let joined = lines.join(" ");
    let stripped = strip_inline_tags(&joined);
    let decoded = decode_html_entities(&stripped);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct PendingCue<'a> {
    start_ms: i64,
    end_ms: i64,
    lines: Vec<&'a str>,
}

fn flush_pending_cue(pending: Option<PendingCue<'_>>, out: &mut Vec<(i64, i64, String)>) {
    let Some(cue) = pending else {
        return;
    };
    let raw_text = normalize_cue_text(&cue.lines);
    if !raw_text.is_empty() {
        out.push((cue.start_ms, cue.end_ms, raw_text));
    }
}

fn parse_block<'a>(block: &[&'a str], out: &mut Vec<(i64, i64, String)>) {
    let Some(first) = block.first() else {
        return;
    };
    if is_skipped_vtt_block(first.trim()) {
        return;
    }

    let mut pending: Option<PendingCue<'a>> = None;

    for (idx, &line) in block.iter().enumerate() {
        if let Some((start_ms, end_ms)) = parse_timing_line(line) {
            flush_pending_cue(pending.take(), out);
            pending = Some(PendingCue {
                start_ms,
                end_ms,
                lines: Vec::new(),
            });
            continue;
        }

        if let Some(active) = pending.as_mut() {
            let trimmed = line.trim();
            let is_srt_sequence_before_timing = !active.lines.is_empty()
                && !trimmed.is_empty()
                && trimmed.bytes().all(|b| b.is_ascii_digit())
                && block
                    .get(idx + 1)
                    .is_some_and(|next| parse_timing_line(next).is_some());

            if !is_srt_sequence_before_timing {
                active.lines.push(line);
            }
        }
    }

    flush_pending_cue(pending, out);
}

#[must_use]
pub fn parse_subtitles(content: &str) -> Vec<ParsedSubtitleCue> {
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");

    let mut raw_cues = Vec::new();
    let mut current_block = Vec::new();

    for line in normalized.split('\n') {
        if line.trim().is_empty() {
            if !current_block.is_empty() {
                parse_block(&current_block, &mut raw_cues);
                current_block.clear();
            }
        } else {
            current_block.push(line);
        }
    }
    if !current_block.is_empty() {
        parse_block(&current_block, &mut raw_cues);
    }

    raw_cues.sort_by_key(|(start_ms, end_ms, _)| (*start_ms, *end_ms));

    let mut seen = HashSet::with_capacity(raw_cues.len());
    raw_cues
        .into_iter()
        .filter(|(start_ms, end_ms, raw_text)| {
            seen.insert((*start_ms, *end_ms, raw_text.to_lowercase()))
        })
        .map(|(start_ms, end_ms, raw_text)| {
            let repaired_text = repair_technical_glossary(&raw_text);
            ParsedSubtitleCue {
                start_ms,
                end_ms,
                raw_text,
                repaired_text,
            }
        })
        .collect()
}

fn format_timestamp(ms: i64, millis_sep: char) -> String {
    let clamped = ms.max(0);
    let hours = clamped / 3_600_000;
    let minutes = (clamped % 3_600_000) / 60_000;
    let seconds = (clamped % 60_000) / 1_000;
    let millis = clamped % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}{millis_sep}{millis:03}")
}

fn cue_export_text(cue: &ParsedSubtitleCue) -> &str {
    if cue.repaired_text.is_empty() {
        &cue.raw_text
    } else {
        &cue.repaired_text
    }
}

#[must_use]
pub fn format_as_vtt(cues: &[ParsedSubtitleCue]) -> String {
    let mut out = String::from("WEBVTT\n");
    for cue in cues {
        let _ = writeln!(
            out,
            "\n{} --> {}\n{}",
            format_timestamp(cue.start_ms, '.'),
            format_timestamp(cue.end_ms, '.'),
            cue_export_text(cue),
        );
    }
    out
}

#[must_use]
pub fn format_as_srt(cues: &[ParsedSubtitleCue]) -> String {
    let mut out = String::new();
    for (idx, cue) in cues.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "{}\n{} --> {}\n{}",
            idx + 1,
            format_timestamp(cue.start_ms, ','),
            format_timestamp(cue.end_ms, ','),
            cue_export_text(cue),
        );
    }
    out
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

fn rebuild_lecture_subtitle_fts(
    tx: &Transaction<'_>,
    course_id: i64,
    lecture_id: i64,
) -> AppResult<()> {
    tx.execute(
        "DELETE FROM library_search_fts WHERE source_type = ?1 AND lecture_id = ?2",
        params![SUBTITLE_FTS_SOURCE, lecture_id],
    )?;
    tx.execute(
        "INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
         SELECT ?1, ?2, lecture_id, start_ms, repaired_text
         FROM subtitle_cues
         WHERE lecture_id = ?3
         ORDER BY start_ms ASC, id ASC",
        params![SUBTITLE_FTS_SOURCE, course_id, lecture_id],
    )?;
    Ok(())
}

pub fn ingest_lecture_subtitles(
    db: &Database,
    lecture_id: i64,
    lang: &str,
    raw_content: &str,
) -> AppResult<usize> {
    let default_model = StaticEmbeddingModel::default();
    ingest_lecture_subtitles_with_embedder(db, &default_model, lecture_id, lang, raw_content)
}

pub fn ingest_lecture_subtitles_with_embedder(
    db: &Database,
    embedder: &StaticEmbeddingModel,
    lecture_id: i64,
    lang: &str,
    raw_content: &str,
) -> AppResult<usize> {
    let normalized_lang = lang.trim();
    if normalized_lang.is_empty() {
        return Err(AppError::InvalidInput(
            "subtitle language must not be empty".to_string(),
        ));
    }

    let parsed = parse_subtitles(raw_content);
    let embedded_cues: Vec<(&ParsedSubtitleCue, Vec<u8>)> = parsed
        .iter()
        .map(|cue| {
            let blob = encode_embedding(&embedder.embed_text(cue_export_text(cue)));
            (cue, blob)
        })
        .collect();

    db.with_tx(|tx| {
        let course_id = require_lecture_course_id(tx, lecture_id)?;

        tx.execute(
            "DELETE FROM subtitle_cues WHERE lecture_id = ?1 AND lang = ?2",
            params![lecture_id, normalized_lang],
        )?;

        {
            let mut insert_stmt = tx.prepare(
                "INSERT INTO subtitle_cues (lecture_id, lang, start_ms, end_ms, raw_text, repaired_text, embedding_blob)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;

            for (cue, embedding_blob) in &embedded_cues {
                insert_stmt.execute(params![
                    lecture_id,
                    normalized_lang,
                    cue.start_ms,
                    cue.end_ms,
                    cue.raw_text,
                    cue.repaired_text,
                    embedding_blob,
                ])?;
            }
        }

        // Rebuild subtitle FTS rows for this lecture across all stored languages so
        // re-ingestion stays idempotent without wiping sibling language tracks.
        rebuild_lecture_subtitle_fts(tx, course_id, lecture_id)?;

        Ok(parsed.len())
    })
}

pub fn shift_subtitle_waveform_sync_in_db(
    db: &Database,
    lecture_id: i64,
    lang: &str,
    two_point_anchor: TwoPointAnchorDto,
) -> AppResult<SubtitleSyncResultDto> {
    let normalized_lang = lang.trim();
    if normalized_lang.is_empty() {
        return Err(AppError::InvalidInput(
            "subtitle language must not be empty".to_string(),
        ));
    }

    let transform = LinearTimeTransform::from_two_point_anchor(two_point_anchor)?;

    db.with_tx(|tx| {
        let course_id = require_lecture_course_id(tx, lecture_id)?;

        let cues: Vec<(i64, i64, i64)> = {
            let mut select_stmt = tx.prepare(
                "SELECT id, start_ms, end_ms
                 FROM subtitle_cues
                 WHERE lecture_id = ?1 AND lang = ?2
                 ORDER BY start_ms ASC, id ASC",
            )?;
            let rows = select_stmt.query_map(params![lecture_id, normalized_lang], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        {
            let mut update_stmt = tx.prepare(
                "UPDATE subtitle_cues
                 SET start_ms = ?1, end_ms = ?2
                 WHERE id = ?3",
            )?;
            for &(cue_id, start_ms, end_ms) in &cues {
                let (new_start, new_end) = transform.apply(start_ms, end_ms);
                update_stmt.execute(params![new_start, new_end, cue_id])?;
            }
        }

        rebuild_lecture_subtitle_fts(tx, course_id, lecture_id)?;

        Ok(SubtitleSyncResultDto {
            lecture_id,
            lang: normalized_lang.to_string(),
            cues_updated: cues.len(),
            scale: transform.scale,
            offset_ms: transform.offset_ms,
        })
    })
}

fn query_cues_for_lang(
    conn: &Connection,
    lecture_id: i64,
    lang: &str,
) -> AppResult<Vec<SubtitleCueDto>> {
    let mut stmt = conn.prepare(
        "SELECT id, lecture_id, lang, start_ms, end_ms, raw_text, repaired_text
         FROM subtitle_cues
         WHERE lecture_id = ?1 AND lang = ?2
         ORDER BY start_ms ASC, id ASC",
    )?;

    let rows = stmt.query_map(params![lecture_id, lang], |row| {
        Ok(SubtitleCueDto {
            id: row.get(0)?,
            lecture_id: row.get(1)?,
            lang: row.get(2)?,
            start_ms: row.get(3)?,
            end_ms: row.get(4)?,
            raw_text: row.get(5)?,
            repaired_text: row.get(6)?,
        })
    })?;

    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_dual_subtitles_from_db(
    db: &Database,
    lecture_id: i64,
    primary_lang: &str,
    secondary_lang: Option<&str>,
) -> AppResult<DualSubtitlesDto> {
    let primary = primary_lang.trim();
    if primary.is_empty() {
        return Err(AppError::InvalidInput(
            "primary subtitle language must not be empty".to_string(),
        ));
    }

    let secondary = secondary_lang
        .map(str::trim)
        .filter(|lang| !lang.is_empty());

    db.with_conn(|conn| {
        let primary_cues = query_cues_for_lang(conn, lecture_id, primary)?;
        let secondary_cues = match secondary {
            Some(lang) => query_cues_for_lang(conn, lecture_id, lang)?,
            None => Vec::new(),
        };

        let mut lang_stmt = conn.prepare(
            "SELECT DISTINCT lang
             FROM subtitle_cues
             WHERE lecture_id = ?1
             ORDER BY lang ASC",
        )?;
        let available_langs = lang_stmt
            .query_map(params![lecture_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(DualSubtitlesDto {
            lecture_id,
            primary_lang: primary.to_string(),
            secondary_lang: secondary.map(str::to_string),
            primary_cues,
            secondary_cues,
            available_langs,
        })
    })
}

#[tauri::command]
pub async fn get_dual_subtitles(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    primary_lang: String,
    secondary_lang: Option<String>,
) -> AppResult<DualSubtitlesDto> {
    get_dual_subtitles_from_db(
        &state.db,
        lecture_id,
        &primary_lang,
        secondary_lang.as_deref(),
    )
}

#[tauri::command]
pub async fn shift_subtitle_waveform_sync(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    lang: String,
    two_point_anchor: TwoPointAnchorDto,
) -> AppResult<SubtitleSyncResultDto> {
    shift_subtitle_waveform_sync_in_db(&state.db, lecture_id, &lang, two_point_anchor)
}

#[cfg(test)]
mod tests;
