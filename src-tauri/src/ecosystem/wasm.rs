use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use extism::{Manifest, Plugin, Wasm};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const BUILTIN_SYLLABUS_PLUGIN_ID: &str = "markdown-syllabus-v1";
pub const DEFAULT_WASM_ENTRYPOINT: &str = "export_course";

const PLUGIN_SOURCE_BUILTIN: &str = "builtin";
const PLUGIN_SOURCE_USER_FILE: &str = "user_file";
const PLUGIN_TIMEOUT: Duration = Duration::from_secs(10);
const PLUGIN_MAX_MEMORY_PAGES: u32 = 256;

const BUILTIN_SYLLABUS_WAT: &str = r##"
(module
  (import "extism:host/env" "input_length" (func $input_length (result i64)))
  (import "extism:host/env" "input_load_u8" (func $input_load_u8 (param i64) (result i32)))
  (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
  (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
  (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))

  (memory 1)
  (data (i32.const 0) "# Lectra WASM Export\n\n```json\n")
  (data (i32.const 32) "\n```\n")

  (func $export_course (export "export_course") (result i32)
    (local $in_len i64)
    (local $header_len i64)
    (local $footer_len i64)
    (local $total_len i64)
    (local $out_ptr i64)
    (local $i i64)

    (local.set $in_len (call $input_length))
    (local.set $header_len (i64.const 30))
    (local.set $footer_len (i64.const 5))
    (local.set $total_len
      (i64.add
        (i64.add (local.get $header_len) (local.get $in_len))
        (local.get $footer_len)))
    (local.set $out_ptr (call $alloc (local.get $total_len)))

    (local.set $i (i64.const 0))
    (block $header_done
      (loop $header_loop
        (br_if $header_done (i64.ge_u (local.get $i) (local.get $header_len)))
        (call $store_u8
          (i64.add (local.get $out_ptr) (local.get $i))
          (i32.load8_u (i32.wrap_i64 (local.get $i))))
        (local.set $i (i64.add (local.get $i) (i64.const 1)))
        (br $header_loop)
      )
    )

    (local.set $i (i64.const 0))
    (block $body_done
      (loop $body_loop
        (br_if $body_done (i64.ge_u (local.get $i) (local.get $in_len)))
        (call $store_u8
          (i64.add (i64.add (local.get $out_ptr) (local.get $header_len)) (local.get $i))
          (call $input_load_u8 (local.get $i)))
        (local.set $i (i64.add (local.get $i) (i64.const 1)))
        (br $body_loop)
      )
    )

    (local.set $i (i64.const 0))
    (block $footer_done
      (loop $footer_loop
        (br_if $footer_done (i64.ge_u (local.get $i) (local.get $footer_len)))
        (call $store_u8
          (i64.add
            (i64.add (i64.add (local.get $out_ptr) (local.get $header_len)) (local.get $in_len))
            (local.get $i))
          (i32.load8_u (i32.add (i32.const 32) (i32.wrap_i64 (local.get $i)))))
        (local.set $i (i64.add (local.get $i) (i64.const 1)))
        (br $footer_loop)
      )
    )

    (call $output_set (local.get $out_ptr) (local.get $total_len))
    (i32.const 0)
  )
)
"##;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmPluginInfoDto {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub source: String,
    pub entrypoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmExportResultDto {
    pub plugin_id: String,
    pub course_id: i64,
    pub content: String,
    pub saved_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CourseExportPayload {
    course: ExportCourseMeta,
    sections: Vec<ExportSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExportCourseMeta {
    id: i64,
    account_id: String,
    title: String,
    instructor_name: Option<String>,
    total_duration_sec: i64,
    completion_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExportSection {
    id: i64,
    object_index: i64,
    title: String,
    is_pruned: bool,
    lectures: Vec<ExportLecture>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExportLecture {
    id: i64,
    object_index: i64,
    title: String,
    asset_type: String,
    duration_sec: i64,
    last_position_sec: i64,
    is_completed: bool,
    notes: Vec<ExportNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExportNote {
    id: String,
    position_sec: i64,
    note_type: String,
    markdown_body: String,
    transcript_anchor_text: Option<String>,
}

fn builtin_syllabus_plugin_info() -> WasmPluginInfoDto {
    WasmPluginInfoDto {
        id: BUILTIN_SYLLABUS_PLUGIN_ID.to_string(),
        name: "Markdown Syllabus Exporter".to_string(),
        version: "1.0.0".to_string(),
        description:
            "Sandboxed Extism WASM exporter that wraps a course syllabus and notes into Markdown."
                .to_string(),
        source: PLUGIN_SOURCE_BUILTIN.to_string(),
        entrypoint: DEFAULT_WASM_ENTRYPOINT.to_string(),
    }
}

fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn plugins_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("plugins")
}

pub fn compile_builtin_syllabus_wasm() -> AppResult<Vec<u8>> {
    wat::parse_str(BUILTIN_SYLLABUS_WAT).map_err(|err| {
        AppError::WasmPlugin(format!("failed to compile built-in WAT module: {err}"))
    })
}

pub fn list_wasm_plugins_in_dir(data_dir: &Path) -> AppResult<Vec<WasmPluginInfoDto>> {
    let mut plugins = vec![builtin_syllabus_plugin_info()];
    let dir = plugins_dir(data_dir);
    if !dir.is_dir() {
        return Ok(plugins);
    }

    let mut user_plugins = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_wasm = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wasm"));
        if !is_wasm {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_valid_plugin_id(stem) || stem == BUILTIN_SYLLABUS_PLUGIN_ID {
            continue;
        }

        user_plugins.push(WasmPluginInfoDto {
            id: stem.to_string(),
            name: stem.replace(['-', '_'], " "),
            version: "user".to_string(),
            description: format!("User-installed WASM plugin ({stem}.wasm)"),
            source: PLUGIN_SOURCE_USER_FILE.to_string(),
            entrypoint: DEFAULT_WASM_ENTRYPOINT.to_string(),
        });
    }

    user_plugins.sort_by(|a, b| a.id.cmp(&b.id));
    plugins.extend(user_plugins);
    Ok(plugins)
}

fn resolve_plugin_bytes(data_dir: &Path, plugin_id: &str) -> AppResult<Vec<u8>> {
    if !is_valid_plugin_id(plugin_id) {
        return Err(AppError::InvalidInput(format!(
            "invalid WASM plugin_id '{plugin_id}'"
        )));
    }

    if plugin_id == BUILTIN_SYLLABUS_PLUGIN_ID {
        return compile_builtin_syllabus_wasm();
    }

    let path = plugins_dir(data_dir).join(format!("{plugin_id}.wasm"));
    if !path.is_file() {
        return Err(AppError::NotFound(format!(
            "WASM plugin '{plugin_id}' not found"
        )));
    }

    Ok(std::fs::read(&path)?)
}

fn build_course_export_payload(db: &Database, course_id: i64) -> AppResult<CourseExportPayload> {
    if course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {course_id}"
        )));
    }

    db.with_conn(|conn| {
        let course = conn
            .query_row(
                "SELECT id, account_id, title, instructor_name, total_duration_sec, completion_ratio
                 FROM courses
                 WHERE id = ?1
                 ORDER BY last_accessed_at IS NULL ASC, last_accessed_at DESC, account_id ASC
                 LIMIT 1",
                params![course_id],
                |row| {
                    Ok(ExportCourseMeta {
                        id: row.get(0)?,
                        account_id: row.get(1)?,
                        title: row.get(2)?,
                        instructor_name: row.get(3)?,
                        total_duration_sec: row.get(4)?,
                        completion_ratio: row.get(5)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("course {course_id} not found")))?;

        let mut note_stmt = conn.prepare(
            "SELECT n.id, n.lecture_id, n.position_sec, n.note_type, n.markdown_body, n.transcript_anchor_text
             FROM notes n
             INNER JOIN lectures l ON l.id = n.lecture_id
             WHERE l.course_id = ?1 AND l.account_id = ?2
             ORDER BY n.lecture_id ASC, n.position_sec ASC, n.updated_at ASC, n.id ASC",
        )?;
        let note_rows = note_stmt.query_map(params![course.id, course.account_id], |row| {
            let lecture_id: i64 = row.get(1)?;
            Ok((
                lecture_id,
                ExportNote {
                    id: row.get(0)?,
                    position_sec: row.get(2)?,
                    note_type: row.get(3)?,
                    markdown_body: row.get(4)?,
                    transcript_anchor_text: row.get(5)?,
                },
            ))
        })?;

        let mut notes_by_lecture: HashMap<i64, Vec<ExportNote>> = HashMap::new();
        for note in note_rows {
            let (lecture_id, note) = note?;
            notes_by_lecture.entry(lecture_id).or_default().push(note);
        }

        let mut lecture_stmt = conn.prepare(
            "SELECT id, section_id, object_index, title, asset_type, duration_sec, last_position_sec, is_completed
             FROM lectures
             WHERE course_id = ?1 AND account_id = ?2
             ORDER BY section_id ASC, object_index ASC, id ASC",
        )?;
        let lecture_rows = lecture_stmt.query_map(params![course.id, course.account_id], |row| {
            let id: i64 = row.get(0)?;
            let section_id: i64 = row.get(1)?;
            let is_completed: i64 = row.get(7)?;
            Ok((
                section_id,
                ExportLecture {
                    id,
                    object_index: row.get(2)?,
                    title: row.get(3)?,
                    asset_type: row.get(4)?,
                    duration_sec: row.get(5)?,
                    last_position_sec: row.get(6)?,
                    is_completed: is_completed != 0,
                    notes: notes_by_lecture.remove(&id).unwrap_or_default(),
                },
            ))
        })?;

        let mut lectures_by_section: HashMap<i64, Vec<ExportLecture>> = HashMap::new();
        for lecture in lecture_rows {
            let (section_id, lecture) = lecture?;
            lectures_by_section
                .entry(section_id)
                .or_default()
                .push(lecture);
        }

        let mut section_stmt = conn.prepare(
            "SELECT id, object_index, title, is_pruned
             FROM sections
             WHERE course_id = ?1 AND account_id = ?2
             ORDER BY object_index ASC, id ASC",
        )?;
        let section_rows = section_stmt.query_map(params![course.id, course.account_id], |row| {
            let id: i64 = row.get(0)?;
            let is_pruned: i64 = row.get(3)?;
            Ok(ExportSection {
                id,
                object_index: row.get(1)?,
                title: row.get(2)?,
                is_pruned: is_pruned != 0,
                lectures: lectures_by_section.remove(&id).unwrap_or_default(),
            })
        })?;

        let sections = section_rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(CourseExportPayload { course, sections })
    })
}

pub fn execute_sandboxed_wasm(
    wasm_bytes: Vec<u8>,
    entrypoint: &str,
    payload_bytes: &[u8],
) -> AppResult<String> {
    let manifest = Manifest::new([Wasm::data(wasm_bytes)])
        .disallow_all_hosts()
        .with_memory_max(PLUGIN_MAX_MEMORY_PAGES)
        .with_timeout(PLUGIN_TIMEOUT);

    // Third arg disables WASI; manifest grants zero allowed hosts and zero allowed paths.
    let mut plugin = Plugin::new(&manifest, [], false)
        .map_err(|err| AppError::WasmPlugin(format!("failed to initialize WASM plugin: {err}")))?;

    if !plugin.function_exists(entrypoint) {
        return Err(AppError::WasmPlugin(format!(
            "WASM plugin does not export expected entrypoint '{entrypoint}'"
        )));
    }

    plugin
        .call::<&[u8], String>(entrypoint, payload_bytes)
        .map_err(|err| AppError::WasmPlugin(format!("WASM plugin execution failed: {err}")))
}

pub fn run_wasm_plugin_export_sync(
    db: &Database,
    data_dir: &Path,
    plugin_id: &str,
    course_id: i64,
) -> AppResult<WasmExportResultDto> {
    let plugin_id = plugin_id.trim();
    let wasm_bytes = resolve_plugin_bytes(data_dir, plugin_id)?;
    let payload = build_course_export_payload(db, course_id)?;
    let payload_bytes = serde_json::to_vec_pretty(&payload)?;
    let content = execute_sandboxed_wasm(wasm_bytes, DEFAULT_WASM_ENTRYPOINT, &payload_bytes)?;

    let out_dir = data_dir.join("exports");
    std::fs::create_dir_all(&out_dir)?;
    let output_path = out_dir.join(format!("wasm_{plugin_id}_course_{course_id}.md"));
    std::fs::write(&output_path, content.as_bytes())?;

    Ok(WasmExportResultDto {
        plugin_id: plugin_id.to_string(),
        course_id,
        content,
        saved_path: Some(output_path.to_string_lossy().to_string()),
    })
}

pub fn run_wasm_plugin_export_in_state(
    state: &AppState,
    plugin_id: &str,
    course_id: i64,
) -> AppResult<WasmExportResultDto> {
    run_wasm_plugin_export_sync(&state.db, &state.data_dir, plugin_id, course_id)
}

#[tauri::command]
pub fn list_wasm_plugins(state: tauri::State<'_, AppState>) -> AppResult<Vec<WasmPluginInfoDto>> {
    list_wasm_plugins_in_dir(&state.data_dir)
}

#[tauri::command]
pub async fn run_wasm_plugin_export(
    state: tauri::State<'_, AppState>,
    plugin_id: String,
    course_id: i64,
) -> AppResult<WasmExportResultDto> {
    let app_state = state.inner().clone();

    tokio::task::spawn_blocking(move || {
        run_wasm_plugin_export_in_state(&app_state, &plugin_id, course_id)
    })
    .await
    .map_err(|err| AppError::WasmPlugin(format!("WASM export worker task failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lectra-wasm-{label}-{}", Uuid::new_v4()))
    }

    fn seed_course(db: &Database) {
        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'key-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, instructor_name, total_duration_sec, completion_ratio)
                 VALUES (42, 'acc-1', 'Rust WASM Systems', 'Ada Lovelace', 3600, 0.5)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                 VALUES (100, 42, 'acc-1', 1, 'Sandboxing', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, last_position_sec, is_completed)
                 VALUES (1001, 100, 42, 'acc-1', 1, 'Extism Host ABI', 'Video', 600, 300, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO notes (id, course_id, lecture_id, position_sec, transcript_anchor_text, note_type, markdown_body, updated_at)
                 VALUES ('note-1', 42, 1001, 120, 'zero allowed hosts', 'note', 'Keep WASI disabled for untrusted exporters.', 1700000000)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn list_wasm_plugins_includes_builtin_and_valid_user_files() {
        let dir = temp_dir("list");
        let plugins_path = dir.join("plugins");
        std::fs::create_dir_all(&plugins_path).unwrap();
        std::fs::write(plugins_path.join("custom_notes.wasm"), b"fake").unwrap();
        std::fs::write(plugins_path.join("alpha-exporter.wasm"), b"fake").unwrap();
        std::fs::write(plugins_path.join("ignored.txt"), b"nope").unwrap();
        std::fs::write(
            plugins_path.join(format!("{BUILTIN_SYLLABUS_PLUGIN_ID}.wasm")),
            b"collision",
        )
        .unwrap();

        let plugins = list_wasm_plugins_in_dir(&dir).unwrap();
        assert_eq!(plugins.len(), 3);
        assert_eq!(plugins[0].id, BUILTIN_SYLLABUS_PLUGIN_ID);
        assert_eq!(plugins[0].source, "builtin");
        assert_eq!(plugins[1].id, "alpha-exporter");
        assert_eq!(plugins[1].source, "user_file");
        assert_eq!(plugins[2].id, "custom_notes");
        assert_eq!(plugins[2].source, "user_file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_markdown_syllabus_wasm_executes_in_extism_and_writes_export_file() {
        let dir = temp_dir("exec");
        let db = Database::open_in_memory().unwrap();
        seed_course(&db);

        let result =
            run_wasm_plugin_export_sync(&db, &dir, BUILTIN_SYLLABUS_PLUGIN_ID, 42).unwrap();

        assert_eq!(result.plugin_id, BUILTIN_SYLLABUS_PLUGIN_ID);
        assert_eq!(result.course_id, 42);
        assert!(result
            .content
            .starts_with("# Lectra WASM Export\n\n```json\n"));
        assert!(result.content.ends_with("\n```\n"));
        assert!(result.content.contains("Rust WASM Systems"));
        assert!(result.content.contains("Extism Host ABI"));
        assert!(result
            .content
            .contains("Keep WASI disabled for untrusted exporters."));

        let saved_path = PathBuf::from(result.saved_path.unwrap());
        assert!(saved_path.is_file());
        assert_eq!(
            saved_path.file_name().and_then(|n| n.to_str()),
            Some("wasm_markdown-syllabus-v1_course_42.md")
        );
        let disk_content = std::fs::read_to_string(&saved_path).unwrap();
        assert_eq!(disk_content, result.content);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_wasm_plugin_export_rejects_traversal_and_missing_plugins() {
        let dir = temp_dir("invalid");
        let db = Database::open_in_memory().unwrap();
        seed_course(&db);

        let traversal = run_wasm_plugin_export_sync(&db, &dir, "../escape", 42).unwrap_err();
        assert_eq!(traversal.code(), "INVALID_INPUT");

        let missing = run_wasm_plugin_export_sync(&db, &dir, "does-not-exist", 42).unwrap_err();
        assert_eq!(missing.code(), "NOT_FOUND");

        let missing_course =
            run_wasm_plugin_export_sync(&db, &dir, BUILTIN_SYLLABUS_PLUGIN_ID, 9999).unwrap_err();
        assert_eq!(missing_course.code(), "NOT_FOUND");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_installed_wasm_file_executes_and_saves_export() {
        let dir = temp_dir("user-file");
        let plugins_path = dir.join("plugins");
        std::fs::create_dir_all(&plugins_path).unwrap();
        let wasm_bytes = compile_builtin_syllabus_wasm().unwrap();
        std::fs::write(plugins_path.join("custom-user.wasm"), wasm_bytes).unwrap();

        let db = Database::open_in_memory().unwrap();
        seed_course(&db);

        let result = run_wasm_plugin_export_sync(&db, &dir, "custom-user", 42).unwrap();
        assert_eq!(result.plugin_id, "custom-user");
        assert!(result.content.contains("Rust WASM Systems"));

        let saved_path = PathBuf::from(result.saved_path.unwrap());
        assert_eq!(
            saved_path.file_name().and_then(|n| n.to_str()),
            Some("wasm_custom-user_course_42.md")
        );
        assert!(saved_path.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
