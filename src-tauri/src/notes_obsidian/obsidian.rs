use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use chrono::Utc;
use notify_debouncer_full::notify::{EventKind, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::notes_obsidian::{rebuild_lecture_notes_fts, NoteDto, NoteType};
use crate::state::{AppState, Subsystem};

pub const OBSIDIAN_NOTE_UPDATED_EVENT: &str = "lectra://obsidian-note-updated";
pub const OBSIDIAN_DEBOUNCE_DURATION: Duration = Duration::from_millis(350);
const LECTRA_VAULT_SUBDIR: &str = "Lectra";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsidianVaultStatusDto {
    pub configured: bool,
    pub vault_path: Option<String>,
    pub synced_notes: usize,
    pub watching: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsidianNoteUpdatedEvent {
    pub note_id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedObsidianNote {
    pub lectra_note_id: String,
    pub course_id: i64,
    pub lecture_id: i64,
    pub position_sec: i64,
    pub note_type: NoteType,
    pub transcript_anchor: Option<String>,
    pub markdown_body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObsidianSyncAction {
    IgnoredSelfWrite,
    IgnoredNonLectra,
    UpdatedNote(String),
}

#[derive(Debug, Default)]
pub struct ObsidianSyncState {
    vault_path: RwLock<Option<PathBuf>>,
    known_hashes: RwLock<HashMap<PathBuf, String>>,
    watching: AtomicBool,
    watch_generation: AtomicU64,
}

impl ObsidianSyncState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn vault_path(&self) -> Option<PathBuf> {
        self.vault_path
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_vault_path(&self, path: Option<PathBuf>) {
        let mut guard = self
            .vault_path
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = path;
    }

    #[must_use]
    pub fn is_watching(&self) -> bool {
        self.watching.load(Ordering::SeqCst)
    }

    fn mark_watching_started(&self) -> u64 {
        let generation = self.watch_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.watching.store(true, Ordering::SeqCst);
        generation
    }

    fn mark_watching_stopped(&self, generation: u64) {
        if self.watch_generation.load(Ordering::SeqCst) == generation {
            self.watching.store(false, Ordering::SeqCst);
        }
    }

    pub fn record_known_hash(&self, path: PathBuf, hash: String) -> Option<String> {
        self.known_hashes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path, hash)
    }

    fn restore_known_hash(&self, path: &Path, previous: Option<String>) {
        let mut guard = self
            .known_hashes
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match previous {
            Some(hash) => {
                guard.insert(path.to_path_buf(), hash);
            }
            None => {
                guard.remove(path);
            }
        }
    }

    #[must_use]
    pub fn matches_known_hash(&self, path: &Path, sha256: &str) -> bool {
        self.known_hashes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .is_some_and(|known| known == sha256)
    }

    pub fn clear_known_hashes(&self) {
        self.known_hashes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

struct WatchLifecycleGuard {
    obsidian: Arc<ObsidianSyncState>,
    generation: u64,
}

impl Drop for WatchLifecycleGuard {
    fn drop(&mut self) {
        self.obsidian.mark_watching_stopped(self.generation);
    }
}

#[must_use]
pub fn compute_markdown_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn format_yaml_quoted(value: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn format_yaml_scalar(value: &str) -> String {
    let is_plain_safe = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if is_plain_safe {
        value.to_string()
    } else {
        format_yaml_quoted(value)
    }
}

fn parse_yaml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" || trimmed == "~" {
        return None;
    }

    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        if let Ok(decoded) = serde_json::from_str::<String>(trimmed) {
            return Some(decoded);
        }
        return Some(trimmed[1..trimmed.len() - 1].to_string());
    }

    if trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2 {
        return Some(trimmed[1..trimmed.len() - 1].replace("''", "'"));
    }

    Some(trimmed.to_string())
}

#[must_use]
pub fn render_obsidian_markdown(note: &NoteDto) -> String {
    let note_id = format_yaml_scalar(&note.id);
    let anchor = match note.transcript_anchor_text.as_deref() {
        Some(text) if !text.is_empty() => format_yaml_quoted(text),
        _ => "null".to_string(),
    };

    format!(
        "---\n\
         lectra_note_id: {note_id}\n\
         course_id: {}\n\
         lecture_id: {}\n\
         position_sec: {}\n\
         note_type: {}\n\
         transcript_anchor: {anchor}\n\
         ---\n\
         {}",
        note.course_id,
        note.lecture_id,
        note.position_sec,
        note.note_type.as_db_str(),
        note.markdown_body,
    )
}

#[must_use]
pub fn parse_obsidian_markdown(raw: &str) -> Option<ParsedObsidianNote> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let rest = content
        .strip_prefix("---\r\n")
        .or_else(|| content.strip_prefix("---\n"))?;

    let mut lectra_note_id: Option<String> = None;
    let mut course_id: Option<i64> = None;
    let mut lecture_id: Option<i64> = None;
    let mut position_sec: Option<i64> = None;
    let mut note_type: Option<NoteType> = None;
    let mut transcript_anchor: Option<String> = None;

    let mut offset = 0usize;
    let mut body_start: Option<usize> = None;

    while offset <= rest.len() {
        let remaining = &rest[offset..];
        let (line_raw, next_offset) = match remaining.find('\n') {
            Some(rel_nl) => (&remaining[..rel_nl], offset + rel_nl + 1),
            None => (remaining, rest.len() + 1),
        };
        let line = line_raw.strip_suffix('\r').unwrap_or(line_raw);

        if line == "---" {
            body_start = Some(next_offset.min(rest.len()));
            break;
        }

        let trimmed_line = line.trim();
        if !trimmed_line.is_empty() && !trimmed_line.starts_with('#') {
            if let Some((key, value)) = line.split_once(':') {
                let value = value.trim();
                match key.trim() {
                    "lectra_note_id" => {
                        lectra_note_id = parse_yaml_string(value).filter(|s| !s.is_empty());
                    }
                    "course_id" => {
                        course_id = value.parse::<i64>().ok();
                    }
                    "lecture_id" => {
                        lecture_id = value.parse::<i64>().ok();
                    }
                    "position_sec" => {
                        position_sec = value.parse::<i64>().ok().filter(|&v| v >= 0);
                    }
                    "note_type" => {
                        note_type =
                            parse_yaml_string(value).and_then(|s| NoteType::from_db_str(&s).ok());
                    }
                    "transcript_anchor" => {
                        transcript_anchor = parse_yaml_string(value).filter(|s| !s.is_empty());
                    }
                    _ => {}
                }
            }
        }

        offset = next_offset;
    }

    let body_offset = body_start?;
    let markdown_body = rest[body_offset..].to_string();

    Some(ParsedObsidianNote {
        lectra_note_id: lectra_note_id?,
        course_id: course_id?,
        lecture_id: lecture_id?,
        position_sec: position_sec?,
        note_type: note_type?,
        transcript_anchor,
        markdown_body,
    })
}

fn sanitize_filename_component(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn normalize_existing_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn compute_rel_path(vault_path: &Path, tracked_file: &Path) -> Option<String> {
    let canonical_vault = normalize_existing_path(vault_path);
    let rel = tracked_file.strip_prefix(&canonical_vault).ok()?;
    let joined = rel
        .components()
        .map(|comp| comp.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    (!joined.is_empty()).then_some(joined)
}

fn list_all_notes_from_db(db: &Database) -> AppResult<Vec<NoteDto>> {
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
             ORDER BY course_id ASC, lecture_id ASC, position_sec ASC, id ASC",
        )?;

        let mut notes = Vec::new();
        let mut rows = stmt.query([])?;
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

fn count_synced_notes_in_db(db: &Database) -> AppResult<usize> {
    db.with_conn(|conn| {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM notes
             WHERE obsidian_rel_path IS NOT NULL
               AND obsidian_file_hash IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    })
}

pub fn write_note_to_obsidian(state: &AppState, note: &NoteDto) -> AppResult<Option<String>> {
    let Some(vault_path) = state.obsidian.vault_path() else {
        return Ok(None);
    };

    let safe_note_id = sanitize_filename_component(&note.id);
    let course_dir_name = format!("course_{}", note.course_id);
    let file_name = format!("lecture_{}_{safe_note_id}.md", note.lecture_id);
    let rel_path = format!("{LECTRA_VAULT_SUBDIR}/{course_dir_name}/{file_name}");

    let course_dir = vault_path.join(LECTRA_VAULT_SUBDIR).join(&course_dir_name);
    std::fs::create_dir_all(&course_dir)?;

    let final_path = course_dir.join(&file_name);
    let tracked_path = normalize_existing_path(&course_dir).join(&file_name);

    let markdown = render_obsidian_markdown(note);
    let bytes = markdown.as_bytes();
    let sha256 = compute_markdown_sha256(bytes);

    let temp_path = course_dir.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    std::fs::write(&temp_path, bytes)?;

    // Record the hash before the atomic rename so any OS watcher callback fired immediately
    // after rename observes the exact digest and skips re-importing Lectra's own write.
    let previous_hash = state
        .obsidian
        .record_known_hash(tracked_path.clone(), sha256.clone());

    let commit_result = state.db.with_tx(|tx| {
        tx.execute(
            "UPDATE notes
             SET obsidian_rel_path = ?1, obsidian_file_hash = ?2
             WHERE id = ?3",
            params![&rel_path, &sha256, &note.id],
        )?;
        std::fs::rename(&temp_path, &final_path)?;
        Ok(())
    });

    if let Err(err) = commit_result {
        let _ = std::fs::remove_file(&temp_path);
        state
            .obsidian
            .restore_known_hash(&tracked_path, previous_hash);
        return Err(err);
    }

    Ok(Some(rel_path))
}

pub fn handle_obsidian_file_change(state: &AppState, path: &Path) -> AppResult<ObsidianSyncAction> {
    if !is_markdown_path(path) || !path.is_file() {
        return Ok(ObsidianSyncAction::IgnoredNonLectra);
    }

    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ObsidianSyncAction::IgnoredNonLectra);
        }
        Err(err) => return Err(err.into()),
    };

    let sha256 = compute_markdown_sha256(&bytes);
    let tracked_path = normalize_existing_path(path);

    if state.obsidian.matches_known_hash(&tracked_path, &sha256) {
        return Ok(ObsidianSyncAction::IgnoredSelfWrite);
    }

    let Ok(raw) = std::str::from_utf8(&bytes) else {
        return Ok(ObsidianSyncAction::IgnoredNonLectra);
    };

    let Some(parsed) = parse_obsidian_markdown(raw) else {
        return Ok(ObsidianSyncAction::IgnoredNonLectra);
    };

    let rel_path = state
        .obsidian
        .vault_path()
        .and_then(|vault| compute_rel_path(&vault, &tracked_path));

    let action = state.db.with_tx(|tx| {
        let existing: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT lecture_id, obsidian_file_hash
                 FROM notes
                 WHERE id = ?1",
                params![&parsed.lectra_note_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((lecture_id, stored_hash)) = existing else {
            return Ok(ObsidianSyncAction::IgnoredNonLectra);
        };

        if stored_hash.as_deref() == Some(sha256.as_str()) {
            return Ok(ObsidianSyncAction::IgnoredSelfWrite);
        }

        let updated_at = Utc::now().timestamp();
        tx.execute(
            "UPDATE notes
             SET markdown_body = ?1,
                 position_sec = ?2,
                 obsidian_file_hash = ?3,
                 obsidian_rel_path = COALESCE(?4, obsidian_rel_path),
                 updated_at = ?5
             WHERE id = ?6",
            params![
                &parsed.markdown_body,
                parsed.position_sec,
                &sha256,
                &rel_path,
                updated_at,
                &parsed.lectra_note_id,
            ],
        )?;

        rebuild_lecture_notes_fts(tx, lecture_id)?;
        Ok(ObsidianSyncAction::UpdatedNote(parsed.lectra_note_id))
    })?;

    if matches!(
        action,
        ObsidianSyncAction::IgnoredSelfWrite | ObsidianSyncAction::UpdatedNote(_)
    ) {
        state.obsidian.record_known_hash(tracked_path, sha256);
    }

    Ok(action)
}

fn process_debounced_events<F>(state: &AppState, result: DebounceEventResult, mut on_updated: F)
where
    F: FnMut(&str, &Path),
{
    match result {
        Ok(events) => {
            let mut visited = HashSet::new();
            for event in events {
                if !matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any
                ) {
                    continue;
                }
                for path in &event.paths {
                    if !is_markdown_path(path) || !visited.insert(path.clone()) {
                        continue;
                    }
                    match handle_obsidian_file_change(state, path) {
                        Ok(ObsidianSyncAction::UpdatedNote(note_id)) => {
                            on_updated(&note_id, path);
                        }
                        Ok(
                            ObsidianSyncAction::IgnoredSelfWrite
                            | ObsidianSyncAction::IgnoredNonLectra,
                        ) => {}
                        Err(err) => {
                            tracing::warn!(
                                path = %path.display(),
                                error = %err,
                                "failed to process Obsidian file change"
                            );
                        }
                    }
                }
            }
        }
        Err(errors) => {
            for err in errors {
                tracing::warn!(error = %err, "Obsidian filesystem watcher reported error");
            }
        }
    }
}

pub fn get_obsidian_status_from_state(state: &AppState) -> AppResult<ObsidianVaultStatusDto> {
    let vault_path = state.obsidian.vault_path();
    let configured = vault_path.is_some();
    let synced_notes = if configured {
        count_synced_notes_in_db(&state.db)?
    } else {
        0
    };
    let watching = configured
        && state.obsidian.is_watching()
        && !state.tokens.subsystem(Subsystem::Obsidian).is_cancelled();

    Ok(ObsidianVaultStatusDto {
        configured,
        vault_path: vault_path.map(|path| path.to_string_lossy().into_owned()),
        synced_notes,
        watching,
    })
}

fn validate_vault_directory(raw_vault_path: &str) -> AppResult<PathBuf> {
    let trimmed = raw_vault_path.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "Obsidian vault_path must not be empty".to_string(),
        ));
    }

    let vault_dir = PathBuf::from(trimmed);
    if !vault_dir.exists() {
        return Err(AppError::InvalidInput(format!(
            "Obsidian vault directory does not exist: {}",
            vault_dir.display()
        )));
    }
    if !vault_dir.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "Obsidian vault path is not a directory: {}",
            vault_dir.display()
        )));
    }

    Ok(normalize_existing_path(&vault_dir))
}

fn prepare_vault_and_export(state: &AppState, canonical_vault: PathBuf) -> AppResult<PathBuf> {
    let lectra_dir = canonical_vault.join(LECTRA_VAULT_SUBDIR);
    std::fs::create_dir_all(&lectra_dir)?;

    state.obsidian.clear_known_hashes();
    state.obsidian.set_vault_path(Some(canonical_vault));

    let existing_notes = list_all_notes_from_db(&state.db)?;
    for note in &existing_notes {
        write_note_to_obsidian(state, note)?;
    }

    Ok(lectra_dir)
}

fn spawn_obsidian_watcher<F>(
    state: AppState,
    lectra_dir: PathBuf,
    debounce: Duration,
    token: CancellationToken,
    on_updated: F,
) -> AppResult<()>
where
    F: FnMut(&str, &Path) + Send + 'static,
{
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DebounceEventResult>();
    let mut debouncer = new_debouncer(debounce, None, move |result: DebounceEventResult| {
        let _ = tx.send(result);
    })
    .map_err(|err| AppError::ObsidianSync(format!("failed to create Obsidian watcher: {err}")))?;

    debouncer
        .watch(&lectra_dir, RecursiveMode::Recursive)
        .map_err(|err| {
            AppError::ObsidianSync(format!(
                "failed to watch Obsidian directory {}: {err}",
                lectra_dir.display()
            ))
        })?;

    let generation = state.obsidian.mark_watching_started();
    let mut callback = on_updated;

    tokio::spawn(async move {
        let _debouncer = debouncer;
        let _guard = WatchLifecycleGuard {
            obsidian: Arc::clone(&state.obsidian),
            generation,
        };

        tracing::info!(
            dir = %lectra_dir.display(),
            "Obsidian bidirectional sync watcher started"
        );

        loop {
            tokio::select! {
                () = token.cancelled() => {
                    tracing::info!(dir = %lectra_dir.display(), "Obsidian sync watcher stopped");
                    break;
                }
                maybe_result = rx.recv() => {
                    let Some(result) = maybe_result else {
                        break;
                    };
                    process_debounced_events(&state, result, &mut callback);
                }
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn configure_obsidian_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    vault_path: String,
) -> AppResult<ObsidianVaultStatusDto> {
    let canonical_vault = validate_vault_directory(&vault_path)?;
    let token = state.tokens.reset_subsystem(Subsystem::Obsidian);
    let lectra_dir = prepare_vault_and_export(&state, canonical_vault)?;

    let emit_app = app.clone();
    spawn_obsidian_watcher(
        state.inner().clone(),
        lectra_dir,
        OBSIDIAN_DEBOUNCE_DURATION,
        token,
        move |note_id, path| {
            let payload = ObsidianNoteUpdatedEvent {
                note_id: note_id.to_string(),
                path: path.to_string_lossy().into_owned(),
            };
            if let Err(err) = emit_app.emit(OBSIDIAN_NOTE_UPDATED_EVENT, payload) {
                tracing::warn!(
                    error = %err,
                    "failed to emit Obsidian note updated event"
                );
            }
        },
    )?;

    get_obsidian_status_from_state(&state)
}

#[tauri::command]
pub async fn get_obsidian_status(
    state: tauri::State<'_, AppState>,
) -> AppResult<ObsidianVaultStatusDto> {
    get_obsidian_status_from_state(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes_obsidian::{
        list_lecture_notes_from_db, save_anchored_note_in_db, save_anchored_note_with_sync,
        NoteInputDto,
    };

    fn temp_dir_for(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lectra-obsidian-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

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
    fn frontmatter_render_and_parse_round_trip_preserves_fields_and_exact_body() {
        let note = NoteDto {
            id: "note-uuid-42".to_string(),
            course_id: 10,
            lecture_id: 200,
            position_sec: 135,
            transcript_anchor_text: Some(
                "Borrow checker: \"aliasing XOR mutability\"\nacross stack frames.".to_string(),
            ),
            note_type: NoteType::OcrCode,
            markdown_body: "# Ownership Notes\n\n```rust\nlet x = 1;\n```\n---\nTrailing line\n"
                .to_string(),
            screenshot_path: None,
            obsidian_rel_path: None,
            updated_at: 1_700_000_000,
        };

        let rendered = render_obsidian_markdown(&note);
        let parsed = parse_obsidian_markdown(&rendered).unwrap();

        assert_eq!(parsed.lectra_note_id, note.id);
        assert_eq!(parsed.course_id, note.course_id);
        assert_eq!(parsed.lecture_id, note.lecture_id);
        assert_eq!(parsed.position_sec, note.position_sec);
        assert_eq!(parsed.note_type, note.note_type);
        assert_eq!(parsed.transcript_anchor, note.transcript_anchor_text);
        assert_eq!(parsed.markdown_body, note.markdown_body);

        let crlf_rendered = rendered.replace('\n', "\r\n");
        let parsed_crlf = parse_obsidian_markdown(&crlf_rendered).unwrap();
        assert_eq!(parsed_crlf.lectra_note_id, note.id);
        assert_eq!(parsed_crlf.position_sec, note.position_sec);
        assert_eq!(
            parsed_crlf.markdown_body,
            note.markdown_body.replace('\n', "\r\n")
        );

        let empty_anchor_note = NoteDto {
            id: "plain-1".to_string(),
            course_id: 5,
            lecture_id: 9,
            position_sec: 0,
            transcript_anchor_text: None,
            note_type: NoteType::Highlight,
            markdown_body: String::new(),
            screenshot_path: None,
            obsidian_rel_path: None,
            updated_at: 1_700_000_001,
        };
        let parsed_empty =
            parse_obsidian_markdown(&render_obsidian_markdown(&empty_anchor_note)).unwrap();
        assert_eq!(parsed_empty.transcript_anchor, None);
        assert_eq!(parsed_empty.markdown_body, "");
        assert_eq!(parsed_empty.note_type, NoteType::Highlight);

        assert_eq!(parse_obsidian_markdown("# No frontmatter here\nBody"), None);
        assert_eq!(
            parse_obsidian_markdown("---\ntitle: random obsidian note\n---\nBody"),
            None
        );
    }

    #[test]
    fn write_note_to_obsidian_followed_by_file_change_is_loop_safe_ignored_self_write() {
        let data_dir = temp_dir_for("loop-data");
        let vault_dir = temp_dir_for("loop-vault");
        let state = AppState::new_in_memory(data_dir.clone()).unwrap();
        seed_lecture(&state.db, 10, 100);
        state.obsidian.set_vault_path(Some(vault_dir.clone()));

        let note = save_anchored_note_in_db(
            &state.db,
            &NoteInputDto {
                id: Some("note-loop-1".to_string()),
                lecture_id: 100,
                position_sec: 42,
                transcript_anchor_text: Some("Loop safety anchor cue".to_string()),
                note_type: NoteType::Note,
                markdown_body: "Initial body loopsafetytoken".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        let rel_path = write_note_to_obsidian(&state, &note).unwrap().unwrap();
        assert_eq!(rel_path, "Lectra/course_10/lecture_100_note-loop-1.md");

        let written_path = vault_dir
            .join("Lectra")
            .join("course_10")
            .join("lecture_100_note-loop-1.md");
        let written_bytes = std::fs::read(&written_path).unwrap();
        let expected_hash = compute_markdown_sha256(&written_bytes);

        let (db_rel, db_hash): (Option<String>, Option<String>) = state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT obsidian_rel_path, obsidian_file_hash FROM notes WHERE id = ?1",
                    params![&note.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(db_rel.as_deref(), Some(rel_path.as_str()));
        assert_eq!(db_hash.as_deref(), Some(expected_hash.as_str()));

        let sentinel_ts = 1_111_111_i64;
        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE notes SET updated_at = ?1 WHERE id = ?2",
                    params![sentinel_ts, &note.id],
                )?;
                Ok(())
            })
            .unwrap();

        let action = handle_obsidian_file_change(&state, &written_path).unwrap();
        assert_eq!(action, ObsidianSyncAction::IgnoredSelfWrite);

        let updated_at_after: i64 = state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at FROM notes WHERE id = ?1",
                    params![&note.id],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(updated_at_after, sentinel_ts);
        assert_eq!(std::fs::read(&written_path).unwrap(), written_bytes);

        state.obsidian.clear_known_hashes();
        let action_after_restart = handle_obsidian_file_change(&state, &written_path).unwrap();
        assert_eq!(action_after_restart, ObsidianSyncAction::IgnoredSelfWrite);

        let updated_at_after_restart: i64 = state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at FROM notes WHERE id = ?1",
                    params![&note.id],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(updated_at_after_restart, sentinel_ts);

        drop(state);
        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&vault_dir);
    }

    #[test]
    fn external_obsidian_edit_updates_sqlite_fts_hash_and_ignores_duplicate_event() {
        let data_dir = temp_dir_for("edit-data");
        let vault_dir = temp_dir_for("edit-vault");
        let state = AppState::new_in_memory(data_dir.clone()).unwrap();
        seed_lecture(&state.db, 20, 200);
        state.obsidian.set_vault_path(Some(vault_dir.clone()));

        let note = save_anchored_note_with_sync(
            &state,
            &NoteInputDto {
                id: Some("note-ext-1".to_string()),
                lecture_id: 200,
                position_sec: 30,
                transcript_anchor_text: Some("Concurrency primitive explanation".to_string()),
                note_type: NoteType::Note,
                markdown_body: "Original preedituniqueword notes".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        assert_eq!(
            note.obsidian_rel_path.as_deref(),
            Some("Lectra/course_20/lecture_200_note-ext-1.md")
        );
        assert_eq!(
            state.db.search_fts("preedituniqueword", 10).unwrap().len(),
            1
        );

        let file_path = vault_dir
            .join("Lectra")
            .join("course_20")
            .join("lecture_200_note-ext-1.md");

        let mut edited_note = note.clone();
        edited_note.position_sec = 75;
        edited_note.markdown_body =
            "Externally updated postedituniqueword insights from Obsidian.".to_string();
        let edited_markdown = render_obsidian_markdown(&edited_note);
        std::fs::write(&file_path, edited_markdown.as_bytes()).unwrap();
        let edited_hash = compute_markdown_sha256(edited_markdown.as_bytes());

        let action = handle_obsidian_file_change(&state, &file_path).unwrap();
        assert_eq!(action, ObsidianSyncAction::UpdatedNote(note.id.clone()));

        let stored_notes = list_lecture_notes_from_db(&state.db, 200).unwrap();
        assert_eq!(stored_notes.len(), 1);
        assert_eq!(stored_notes[0].position_sec, 75);
        assert_eq!(stored_notes[0].markdown_body, edited_note.markdown_body);

        let stored_hash: Option<String> = state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT obsidian_file_hash FROM notes WHERE id = ?1",
                    params![&note.id],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(stored_hash.as_deref(), Some(edited_hash.as_str()));

        assert!(state
            .db
            .search_fts("preedituniqueword", 10)
            .unwrap()
            .is_empty());
        let fts_hits = state.db.search_fts("postedituniqueword", 10).unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].timestamp_ms, 75_000);

        let second_action = handle_obsidian_file_change(&state, &file_path).unwrap();
        assert_eq!(second_action, ObsidianSyncAction::IgnoredSelfWrite);

        let non_lectra_path = vault_dir.join("Lectra").join("scratchpad.md");
        std::fs::write(&non_lectra_path, "# Random Obsidian Note\nNot from Lectra.").unwrap();
        assert_eq!(
            handle_obsidian_file_change(&state, &non_lectra_path).unwrap(),
            ObsidianSyncAction::IgnoredNonLectra
        );

        drop(state);
        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&vault_dir);
    }

    #[tokio::test]
    async fn live_debounced_watcher_tracks_external_edits_and_stops_on_cancel() {
        let data_dir = temp_dir_for("watch-data");
        let vault_dir = temp_dir_for("watch-vault");
        let state = AppState::new_in_memory(data_dir.clone()).unwrap();
        seed_lecture(&state.db, 30, 300);

        let saved = save_anchored_note_in_db(
            &state.db,
            &NoteInputDto {
                id: Some("note-watch-1".to_string()),
                lecture_id: 300,
                position_sec: 12,
                transcript_anchor_text: None,
                note_type: NoteType::Note,
                markdown_body: "Before watcher edit".to_string(),
                screenshot_path: None,
            },
        )
        .unwrap();

        let canonical_vault = validate_vault_directory(&vault_dir.to_string_lossy()).unwrap();
        let token = state.tokens.reset_subsystem(Subsystem::Obsidian);
        let lectra_dir = prepare_vault_and_export(&state, canonical_vault).unwrap();

        let (evt_tx, mut evt_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        spawn_obsidian_watcher(
            state.clone(),
            lectra_dir.clone(),
            Duration::from_millis(80),
            token,
            move |note_id, _path| {
                let _ = evt_tx.send(note_id.to_string());
            },
        )
        .unwrap();

        let status = get_obsidian_status_from_state(&state).unwrap();
        assert!(status.configured);
        assert!(status.watching);
        assert_eq!(status.synced_notes, 1);

        let file_path = lectra_dir
            .join("course_30")
            .join("lecture_300_note-watch-1.md");
        let mut updated = saved.clone();
        updated.markdown_body = "Live watcher edited body watchtokenxyz".to_string();
        std::fs::write(&file_path, render_obsidian_markdown(&updated).as_bytes()).unwrap();

        let received = tokio::time::timeout(Duration::from_secs(5), evt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, "note-watch-1");

        let hits = state.db.search_fts("watchtokenxyz", 10).unwrap();
        assert_eq!(hits.len(), 1);

        state.tokens.cancel_subsystem(Subsystem::Obsidian);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stopped_status = get_obsidian_status_from_state(&state).unwrap();
        assert!(!stopped_status.watching);

        drop(state);
        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&vault_dir);
    }
}
