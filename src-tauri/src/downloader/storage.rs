use std::path::{Component, Path, PathBuf};
use std::sync::PoisonError;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::downloader::read_settings;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

const VAULT_FILE_EXTENSION: &str = "lectra";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingFilesAuditReport {
    pub checked_lectures: usize,
    pub missing_lecture_ids: Vec<i64>,
    pub recovered_lecture_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelocateArchiveReport {
    pub old_dir: String,
    pub new_dir: String,
    pub files_moved: usize,
    pub lectures_updated: usize,
    pub courses_updated: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuditableOfflineStatus {
    Complete,
    MissingFiles,
}

struct AuditableLecture {
    id: i64,
    status: AuditableOfflineStatus,
    local_video_path: Option<String>,
    vault_encrypted: bool,
}

fn offline_media_exists(local_video_path: Option<&str>, vault_encrypted: bool) -> bool {
    let Some(trimmed) = local_video_path.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };

    let path = Path::new(trimmed);
    if path.is_file() {
        return true;
    }

    if !vault_encrypted {
        return false;
    }

    let mut appended = path.as_os_str().to_os_string();
    appended.push(".");
    appended.push(VAULT_FILE_EXTENSION);
    Path::new(&appended).is_file() || path.with_extension(VAULT_FILE_EXTENSION).is_file()
}

/// Audits offline lecture files on disk and reconciles `lectures.offline_status`
/// between `'complete'` and `'missing_files'`.
///
/// # Errors
///
/// Returns `AppError::Database` if querying or updating `lectures` fails.
pub fn audit_missing_offline_files_in_db(
    db: &Database,
    course_id: Option<i64>,
) -> AppResult<MissingFilesAuditReport> {
    let lectures = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT l.id, l.offline_status, l.local_video_path, c.local_vault_encrypted
             FROM lectures l
             INNER JOIN courses c
                 ON c.id = l.course_id AND c.account_id = l.account_id
             WHERE l.offline_status IN ('complete', 'missing_files')
               AND (?1 IS NULL OR l.course_id = ?1)
             ORDER BY l.id ASC",
        )?;

        let rows = stmt.query_map(params![course_id], |row| {
            let status_raw: String = row.get(1)?;
            let status = match status_raw.as_str() {
                "complete" => AuditableOfflineStatus::Complete,
                "missing_files" => AuditableOfflineStatus::MissingFiles,
                other => {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        format!("unexpected auditable offline_status '{other}'").into(),
                    ));
                }
            };
            Ok(AuditableLecture {
                id: row.get(0)?,
                status,
                local_video_path: row.get(2)?,
                vault_encrypted: row.get::<_, i64>(3)? != 0,
            })
        })?;

        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;

    let checked_lectures = lectures.len();
    let mut missing_lecture_ids = Vec::new();
    let mut recovered_lecture_ids = Vec::new();

    for lecture in &lectures {
        let exists =
            offline_media_exists(lecture.local_video_path.as_deref(), lecture.vault_encrypted);
        match (lecture.status, exists) {
            (AuditableOfflineStatus::Complete, false) => missing_lecture_ids.push(lecture.id),
            (AuditableOfflineStatus::MissingFiles, true) => recovered_lecture_ids.push(lecture.id),
            (AuditableOfflineStatus::Complete, true)
            | (AuditableOfflineStatus::MissingFiles, false) => {}
        }
    }

    if !missing_lecture_ids.is_empty() || !recovered_lecture_ids.is_empty() {
        db.with_tx(|tx| {
            if !missing_lecture_ids.is_empty() {
                let mut stmt = tx.prepare(
                    "UPDATE lectures
                     SET offline_status = 'missing_files'
                     WHERE id = ?1 AND offline_status = 'complete'",
                )?;
                for &lecture_id in &missing_lecture_ids {
                    stmt.execute(params![lecture_id])?;
                }
            }
            if !recovered_lecture_ids.is_empty() {
                let mut stmt = tx.prepare(
                    "UPDATE lectures
                     SET offline_status = 'complete'
                     WHERE id = ?1 AND offline_status = 'missing_files'",
                )?;
                for &lecture_id in &recovered_lecture_ids {
                    stmt.execute(params![lecture_id])?;
                }
            }
            Ok(())
        })?;
    }

    Ok(MissingFilesAuditReport {
        checked_lectures,
        missing_lecture_ids,
        recovered_lecture_ids,
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_path_for_comparison(path: &Path) -> AppResult<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let lexical = normalize_lexical(&abs);

    // Canonicalize the deepest existing ancestor so symlinks, junctions, and
    // platform path prefixes compare consistently even when the target doesn't exist yet.
    let mut existing = lexical.as_path();
    let mut trailing = Vec::new();
    loop {
        if existing.exists() {
            let mut base = std::fs::canonicalize(existing)?;
            for part in trailing.into_iter().rev() {
                base.push(part);
            }
            return Ok(base);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                trailing.push(name.to_os_string());
                existing = parent;
            }
            _ => return Ok(lexical),
        }
    }
}

fn strip_dir_prefix(path: &Path, prefix: &Path) -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        path.strip_prefix(prefix).ok().map(Path::to_path_buf)
    }

    #[cfg(windows)]
    {
        let path_components: Vec<Component<'_>> = path.components().collect();
        let prefix_components: Vec<Component<'_>> = prefix.components().collect();
        if prefix_components.is_empty() || path_components.len() < prefix_components.len() {
            return None;
        }

        for (p_comp, pre_comp) in path_components.iter().zip(prefix_components.iter()) {
            let lhs = p_comp.as_os_str().to_string_lossy().to_lowercase();
            let rhs = pre_comp.as_os_str().to_string_lossy().to_lowercase();
            if lhs != rhs {
                return None;
            }
        }

        let mut rel = PathBuf::new();
        for comp in &path_components[prefix_components.len()..] {
            rel.push(comp.as_os_str());
        }
        Some(rel)
    }
}

fn rewrite_path_prefix(stored_path: &str, old_dir: &Path, new_dir: &Path) -> Option<String> {
    let trimmed = stored_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel = strip_dir_prefix(&normalize_lexical(Path::new(trimmed)), old_dir)?;
    let rewritten = if rel.as_os_str().is_empty() {
        new_dir.to_path_buf()
    } else {
        new_dir.join(rel)
    };
    Some(rewritten.to_string_lossy().into_owned())
}

fn count_files_recursive(path: &Path) -> AppResult<usize> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(1);
    }
    let mut count = 0usize;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        count = count.saturating_add(count_files_recursive(&entry.path())?);
    }
    Ok(count)
}

fn move_entry(src: &Path, dst: &Path) -> AppResult<usize> {
    let meta = std::fs::symlink_metadata(src)?;
    if !meta.is_dir() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::rename(src, dst).is_err() {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
        }
        return Ok(1);
    }

    if !dst.exists() {
        let file_count = count_files_recursive(src)?;
        if std::fs::rename(src, dst).is_ok() {
            return Ok(file_count);
        }
    }

    std::fs::create_dir_all(dst)?;
    let mut moved = 0usize;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        moved = moved.saturating_add(move_entry(&entry.path(), &dst.join(entry.file_name()))?);
    }
    std::fs::remove_dir(src)?;
    Ok(moved)
}

/// Moves the offline archive directory to `new_dir`, rewrites `courses.local_storage_path`
/// and `lectures.local_video_path` atomically in a single SQLite transaction, and updates
/// `state.downloader_settings.archive_dir`.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` if `new_dir` is empty, matches the current `archive_dir`,
/// is nested inside `archive_dir`, or points to an existing non-directory; `AppError::Io` if
/// moving files fails; or `AppError::Database` if updating SQLite paths fails.
pub fn relocate_archive_directory_in_state(
    state: &AppState,
    new_dir: &Path,
) -> AppResult<RelocateArchiveReport> {
    if new_dir.to_string_lossy().trim().is_empty() {
        return Err(AppError::InvalidInput(
            "new archive directory path must not be empty".to_string(),
        ));
    }

    if new_dir.exists() && !new_dir.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "destination '{}' exists and is not a directory",
            new_dir.display()
        )));
    }

    let old_dir = read_settings(state).archive_dir;
    let old_norm = normalize_path_for_comparison(&old_dir)?;
    let new_norm = normalize_path_for_comparison(new_dir)?;

    if let Some(rel) = strip_dir_prefix(&new_norm, &old_norm) {
        if rel.as_os_str().is_empty() {
            return Err(AppError::InvalidInput(
                "new archive directory must differ from the current archive directory".to_string(),
            ));
        }
        return Err(AppError::InvalidInput(
            "new archive directory must not be nested inside the current archive directory"
                .to_string(),
        ));
    }

    std::fs::create_dir_all(new_dir)?;

    let mut files_moved = 0usize;
    if old_dir.is_dir() {
        for entry in std::fs::read_dir(&old_dir)? {
            let entry = entry?;
            let src = entry.path();
            let dst = new_dir.join(entry.file_name());
            files_moved = files_moved.saturating_add(move_entry(&src, &dst)?);
        }
    }

    let old_prefix = normalize_lexical(&old_dir);
    let (courses_updated, lectures_updated) = state.db.with_tx(|tx| {
        let course_rows: Vec<(i64, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, account_id, local_storage_path
                 FROM courses
                 WHERE local_storage_path IS NOT NULL
                   AND TRIM(local_storage_path) != ''",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut courses_updated = 0usize;
        if !course_rows.is_empty() {
            let mut update_course = tx.prepare(
                "UPDATE courses
                 SET local_storage_path = ?1
                 WHERE id = ?2 AND account_id = ?3",
            )?;
            for (course_id, account_id, stored_path) in &course_rows {
                if let Some(updated_path) = rewrite_path_prefix(stored_path, &old_prefix, new_dir) {
                    update_course.execute(params![updated_path, course_id, account_id])?;
                    courses_updated += 1;
                }
            }
        }

        let lecture_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, local_video_path
                 FROM lectures
                 WHERE local_video_path IS NOT NULL
                   AND TRIM(local_video_path) != ''",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut lectures_updated = 0usize;
        if !lecture_rows.is_empty() {
            let mut update_lecture = tx.prepare(
                "UPDATE lectures
                 SET local_video_path = ?1
                 WHERE id = ?2",
            )?;
            for (lecture_id, stored_path) in &lecture_rows {
                if let Some(updated_path) = rewrite_path_prefix(stored_path, &old_prefix, new_dir) {
                    update_lecture.execute(params![updated_path, lecture_id])?;
                    lectures_updated += 1;
                }
            }
        }

        Ok((courses_updated, lectures_updated))
    })?;

    {
        let mut guard = state
            .downloader_settings
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        guard.archive_dir = new_dir.to_path_buf();
    }

    Ok(RelocateArchiveReport {
        old_dir: old_dir.to_string_lossy().into_owned(),
        new_dir: new_dir.to_string_lossy().into_owned(),
        files_moved,
        lectures_updated,
        courses_updated,
    })
}

/// Audits offline lecture files on disk and marks missing or recovered lectures in SQLite.
///
/// # Errors
///
/// Propagates database errors from `audit_missing_offline_files_in_db`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn audit_missing_offline_files(
    state: tauri::State<'_, AppState>,
    course_id: Option<i64>,
) -> AppResult<MissingFilesAuditReport> {
    audit_missing_offline_files_in_db(&state.db, course_id)
}

/// Relocates the offline archive directory, moves archived files, and rewrites stored paths.
///
/// # Errors
///
/// Propagates validation, filesystem, and database errors from
/// `relocate_archive_directory_in_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn relocate_archive_directory(
    state: tauri::State<'_, AppState>,
    new_path: String,
) -> AppResult<RelocateArchiveReport> {
    relocate_archive_directory_in_state(state.inner(), Path::new(new_path.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("lectra-storage-{label}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed_account_and_course(
        db: &Database,
        course_id: i64,
        vault_encrypted: bool,
        storage_path: Option<&Path>,
    ) {
        let storage_str = storage_path.map(|p| p.to_string_lossy().into_owned());
        db.with_tx(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'key-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, local_vault_encrypted, local_storage_path)
                 VALUES (?1, 'acc-1', ?2, ?3, ?4)",
                params![
                    course_id,
                    format!("Course {course_id}"),
                    i64::from(vault_encrypted),
                    storage_str,
                ],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (?1, ?2, 'acc-1', 1, 'Section 1')",
                params![course_id * 10, course_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn seed_lecture(
        db: &Database,
        lecture_id: i64,
        course_id: i64,
        offline_status: &str,
        local_video_path: Option<&Path>,
    ) {
        let path_str = local_video_path.map(|p| p.to_string_lossy().into_owned());
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, offline_status, local_video_path)
                 VALUES (?1, ?2, ?3, 'acc-1', ?4, ?5, 'Video', ?6, ?7)",
                params![
                    lecture_id,
                    course_id * 10,
                    course_id,
                    lecture_id,
                    format!("Lecture {lecture_id}"),
                    offline_status,
                    path_str,
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn lecture_status(db: &Database, lecture_id: i64) -> String {
        db.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT offline_status FROM lectures WHERE id = ?1",
                params![lecture_id],
                |row| row.get(0),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn audit_marks_deleted_files_missing_keeps_existing_and_recovers_restored() {
        let tmp = TempDirGuard::new("audit-lifecycle");
        let db = Database::open_in_memory().unwrap();
        seed_account_and_course(&db, 100, false, Some(tmp.path()));

        let existing_file = tmp.path().join("lecture_1001.mp4");
        let deleted_file = tmp.path().join("lecture_1002.mp4");
        std::fs::write(&existing_file, b"video-bytes-1").unwrap();
        std::fs::write(&deleted_file, b"video-bytes-2").unwrap();

        seed_lecture(&db, 1001, 100, "complete", Some(&existing_file));
        seed_lecture(&db, 1002, 100, "complete", Some(&deleted_file));
        seed_lecture(&db, 1003, 100, "complete", None);
        seed_lecture(&db, 1004, 100, "none", None);

        std::fs::remove_file(&deleted_file).unwrap();

        let report = audit_missing_offline_files_in_db(&db, Some(100)).unwrap();
        assert_eq!(report.checked_lectures, 3);
        assert_eq!(report.missing_lecture_ids, vec![1002, 1003]);
        assert!(report.recovered_lecture_ids.is_empty());

        assert_eq!(lecture_status(&db, 1001), "complete");
        assert_eq!(lecture_status(&db, 1002), "missing_files");
        assert_eq!(lecture_status(&db, 1003), "missing_files");
        assert_eq!(lecture_status(&db, 1004), "none");

        std::fs::write(&deleted_file, b"restored-video").unwrap();

        let recovery = audit_missing_offline_files_in_db(&db, None).unwrap();
        assert_eq!(recovery.checked_lectures, 3);
        assert!(recovery.missing_lecture_ids.is_empty());
        assert_eq!(recovery.recovered_lecture_ids, vec![1002]);

        assert_eq!(lecture_status(&db, 1001), "complete");
        assert_eq!(lecture_status(&db, 1002), "complete");
        assert_eq!(lecture_status(&db, 1003), "missing_files");
    }

    #[test]
    fn audit_recognizes_vault_encrypted_lectra_files_without_false_positive() {
        let tmp = TempDirGuard::new("audit-vault");
        let db = Database::open_in_memory().unwrap();
        seed_account_and_course(&db, 200, true, Some(tmp.path()));

        let appended_plain = tmp.path().join("lecture_2001.mp4");
        let appended_vault = tmp.path().join("lecture_2001.mp4.lectra");
        std::fs::write(&appended_vault, b"encrypted-a").unwrap();

        let replaced_plain = tmp.path().join("lecture_2002.mp4");
        let replaced_vault = tmp.path().join("lecture_2002.lectra");
        std::fs::write(&replaced_vault, b"encrypted-b").unwrap();

        let missing_plain = tmp.path().join("lecture_2003.mp4");

        seed_lecture(&db, 2001, 200, "complete", Some(&appended_plain));
        seed_lecture(&db, 2002, 200, "complete", Some(&replaced_plain));
        seed_lecture(&db, 2003, 200, "complete", Some(&missing_plain));

        let report = audit_missing_offline_files_in_db(&db, Some(200)).unwrap();
        assert_eq!(report.checked_lectures, 3);
        assert_eq!(report.missing_lecture_ids, vec![2003]);
        assert!(report.recovered_lecture_ids.is_empty());

        assert_eq!(lecture_status(&db, 2001), "complete");
        assert_eq!(lecture_status(&db, 2002), "complete");
        assert_eq!(lecture_status(&db, 2003), "missing_files");

        let restored_vault = tmp.path().join("lecture_2003.mp4.lectra");
        std::fs::write(&restored_vault, b"encrypted-c").unwrap();

        let recovery = audit_missing_offline_files_in_db(&db, Some(200)).unwrap();
        assert!(recovery.missing_lecture_ids.is_empty());
        assert_eq!(recovery.recovered_lecture_ids, vec![2003]);
        assert_eq!(lecture_status(&db, 2003), "complete");
    }

    #[test]
    fn relocate_moves_files_updates_db_atomically_and_rejects_invalid_targets() {
        let root = TempDirGuard::new("relocate");
        let data_dir = root.path().join("data");
        let state = AppState::new_in_memory(data_dir).unwrap();

        let old_archive = read_settings(&state).archive_dir;
        let course_dir = old_archive.join("course_300");
        let attachments_dir = course_dir.join("attachments").join("lecture_3001");
        std::fs::create_dir_all(&attachments_dir).unwrap();

        let video_path = course_dir.join("lecture_3001.mp4");
        let attachment_path = attachments_dir.join("slides.pdf");
        std::fs::write(&video_path, b"mp4-payload").unwrap();
        std::fs::write(&attachment_path, b"pdf-payload").unwrap();

        let unrelated_dir = root.path().join("external_course_400");
        std::fs::create_dir_all(&unrelated_dir).unwrap();
        let unrelated_video = unrelated_dir.join("lecture_4001.mp4");
        std::fs::write(&unrelated_video, b"external-payload").unwrap();

        seed_account_and_course(&state.db, 300, false, Some(&course_dir));
        seed_lecture(&state.db, 3001, 300, "complete", Some(&video_path));

        seed_account_and_course(&state.db, 400, false, Some(&unrelated_dir));
        seed_lecture(&state.db, 4001, 400, "complete", Some(&unrelated_video));

        assert!(matches!(
            relocate_archive_directory_in_state(&state, Path::new("")),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            relocate_archive_directory_in_state(&state, &old_archive),
            Err(AppError::InvalidInput(_))
        ));
        let nested_dest = old_archive.join("nested").join("archive");
        assert!(matches!(
            relocate_archive_directory_in_state(&state, &nested_dest),
            Err(AppError::InvalidInput(_))
        ));

        let new_archive = root.path().join("relocated-archives");
        let report = relocate_archive_directory_in_state(&state, &new_archive).unwrap();

        assert_eq!(report.old_dir, old_archive.to_string_lossy());
        assert_eq!(report.new_dir, new_archive.to_string_lossy());
        assert_eq!(report.files_moved, 2);
        assert_eq!(report.courses_updated, 1);
        assert_eq!(report.lectures_updated, 1);

        let moved_video = new_archive.join("course_300").join("lecture_3001.mp4");
        let moved_attachment = new_archive
            .join("course_300")
            .join("attachments")
            .join("lecture_3001")
            .join("slides.pdf");
        assert!(moved_video.is_file());
        assert!(moved_attachment.is_file());
        assert!(!video_path.exists());
        assert!(!attachment_path.exists());
        assert_eq!(read_settings(&state).archive_dir, new_archive);

        let (stored_course_path, stored_lecture_path, external_course_path): (
            String,
            String,
            String,
        ) = state
            .db
            .with_conn(|conn| {
                let c300: String = conn.query_row(
                    "SELECT local_storage_path FROM courses WHERE id = 300 AND account_id = 'acc-1'",
                    [],
                    |row| row.get(0),
                )?;
                let l3001: String = conn.query_row(
                    "SELECT local_video_path FROM lectures WHERE id = 3001",
                    [],
                    |row| row.get(0),
                )?;
                let c400: String = conn.query_row(
                    "SELECT local_storage_path FROM courses WHERE id = 400 AND account_id = 'acc-1'",
                    [],
                    |row| row.get(0),
                )?;
                Ok((c300, l3001, c400))
            })
            .unwrap();

        assert_eq!(
            PathBuf::from(&stored_course_path),
            new_archive.join("course_300")
        );
        assert_eq!(PathBuf::from(&stored_lecture_path), moved_video);
        assert_eq!(PathBuf::from(&external_course_path), unrelated_dir);

        let audit = audit_missing_offline_files_in_db(&state.db, None).unwrap();
        assert_eq!(audit.checked_lectures, 2);
        assert!(audit.missing_lecture_ids.is_empty());
        assert!(audit.recovered_lecture_ids.is_empty());
    }
}
