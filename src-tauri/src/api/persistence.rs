use std::collections::HashMap;

use rusqlite::params;

use crate::db::Database;
use crate::error::{AppError, AppResult};

use super::{LectureAssetType, ParsedCourse, ParsedCurriculum};

const TITLE_SOURCE_TYPE: &str = "lecture_title";

pub(super) fn persist_synced_courses(
    db: &Database,
    account_id: &str,
    courses: &[ParsedCourse],
    authoritative: bool,
) -> AppResult<()> {
    db.with_tx(|tx| {
        if authoritative {
            tx.execute("UPDATE courses SET is_listed = 0 WHERE account_id = ?1 AND is_listed != 0", [account_id])?;
        }
        let mut save = tx.prepare(
            "INSERT INTO courses (id, account_id, title, instructor_name, thumbnail_url,
                                  total_duration_sec, avg_rating, completion_ratio, is_drm_flagged, is_listed, remote_course_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?11)
             ON CONFLICT(id, account_id) DO UPDATE SET
                 title = excluded.title,
                 remote_course_path = COALESCE(excluded.remote_course_path, courses.remote_course_path),
                 instructor_name = excluded.instructor_name,
                 thumbnail_url = excluded.thumbnail_url,
                 total_duration_sec = excluded.total_duration_sec,
                 avg_rating = excluded.avg_rating,
                 completion_ratio = CASE WHEN courses.last_accessed_at IS NOT NULL OR EXISTS (
                     SELECT 1 FROM lectures WHERE course_id = excluded.id AND account_id = excluded.account_id
                     AND (last_position_sec != 0 OR is_completed != 0)) OR EXISTS (
                     SELECT 1 FROM sections WHERE course_id = excluded.id AND account_id = excluded.account_id AND is_pruned != 0)
                     THEN courses.completion_ratio ELSE excluded.completion_ratio END,
                 is_drm_flagged = CASE WHEN ?10 THEN excluded.is_drm_flagged
                                      ELSE MAX(courses.is_drm_flagged, excluded.is_drm_flagged) END,
                 is_listed = 1
             RETURNING is_drm_flagged"
        )?;
        let mut protect = tx.prepare(
            "UPDATE lectures SET is_drm_protected = 1, stream_url_cache = NULL
             WHERE course_id = ?1 AND account_id = ?2 AND (is_drm_protected = 0 OR stream_url_cache IS NOT NULL)"
        )?;
        for course in courses {
            let protected: bool = save.query_row(params![course.id, account_id, course.title,
                course.instructor_name, course.thumbnail_url, course.total_duration_sec,
                course.avg_rating, course.completion_ratio, course.is_drm_flagged,
                authoritative && course.drm_explicitly_clear,
                course.remote_course_path,
            ], |row| row.get(0))?;
            if protected {
                protect.execute(params![course.id, account_id])?;
            }
        }
        Ok(())
    })
}

pub(super) fn persist_synced_curriculum(
    db: &Database,
    account_id: &str,
    course_id: i64,
    curriculum: &ParsedCurriculum,
) -> AppResult<usize> {
    db.with_tx(|tx| {
        let course_drm: bool = tx.query_row("SELECT is_drm_flagged FROM courses WHERE id = ?1 AND account_id = ?2", params![course_id, account_id], |row| row.get(0))?;
        if curriculum.authoritative {
            tx.execute("UPDATE sections SET is_listed = 0 WHERE course_id = ?1 AND account_id = ?2 AND is_listed != 0", params![course_id, account_id])?;
            tx.execute("UPDATE lectures SET is_listed = 0 WHERE course_id = ?1 AND account_id = ?2 AND is_listed != 0", params![course_id, account_id])?;
        }

        // NULL selects SQLite's next rowid, except a negative-only table needs an explicit positive seed.
        let mut save_section = tx.prepare(
            "INSERT INTO sections (id, course_id, account_id, object_index, title, remote_id, is_listed)
             VALUES (CASE
                       WHEN EXISTS(SELECT 1 FROM sections WHERE account_id = ?2 AND course_id = ?1 AND remote_id = ?5) THEN NULL
                       WHEN ?5 > 0 AND NOT EXISTS(SELECT 1 FROM sections WHERE id = ?5) THEN ?5
                       WHEN NOT EXISTS(SELECT 1 FROM sections WHERE id > 0) THEN 1
                     END, ?1, ?2, ?3, ?4, ?5, 1)
             ON CONFLICT(account_id, course_id, remote_id) DO UPDATE SET
                 object_index = excluded.object_index, title = excluded.title, is_listed = 1
             RETURNING id"
        )?;
        let mut section_ids = HashMap::with_capacity(curriculum.sections.len());
        for section in &curriculum.sections {
            let id: i64 = save_section.query_row(
                params![course_id, account_id, section.object_index, section.title, section.id],
                |row| row.get(0),
            )?;
            section_ids.insert(section.id, id);
        }

        let mut coding_counts = HashMap::new();
        for lecture in &curriculum.lectures {
            if lecture.asset_type == LectureAssetType::CodingExercise {
                *coding_counts.entry(lecture.id).or_insert(0usize) += 1;
            }
        }
        let mut legacy = tx.prepare(
            "UPDATE lectures AS legacy SET remote_class = ?4
             WHERE account_id = ?1 AND course_id = ?2 AND remote_id = ?3 AND remote_class IS NULL
               AND asset_type = 'CodingExercise' AND NOT EXISTS (
                   SELECT 1 FROM lectures WHERE account_id = ?1 AND course_id = ?2
                     AND remote_id = ?3 AND remote_class = ?4
               )"
        )?;
        let mut save_lecture = tx.prepare(
            "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type,
                                  duration_sec, is_drm_protected, stream_url_cache, attachments_json,
                                  remote_id, remote_class, is_listed)
             VALUES (CASE
                       WHEN EXISTS(SELECT 1 FROM lectures WHERE account_id = ?3 AND course_id = ?2 AND remote_id = ?11 AND remote_class = ?12) THEN NULL
                       WHEN NOT EXISTS(SELECT 1 FROM lectures WHERE id = ?11) THEN ?11
                       WHEN NOT EXISTS(SELECT 1 FROM lectures WHERE id > 0) THEN 1
                     END, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)
             ON CONFLICT(account_id, course_id, remote_id, remote_class) DO UPDATE SET
                 section_id = excluded.section_id, object_index = excluded.object_index, title = excluded.title,
                 asset_type = excluded.asset_type, duration_sec = excluded.duration_sec,
                 is_drm_protected = MAX(lectures.is_drm_protected, excluded.is_drm_protected),
                 stream_url_cache = CASE WHEN lectures.is_drm_protected OR excluded.is_drm_protected
                                         THEN NULL ELSE excluded.stream_url_cache END,
                 attachments_json = excluded.attachments_json, is_listed = 1
             RETURNING id"
        )?;
        let mut remove_title = tx.prepare("DELETE FROM library_search_fts WHERE lecture_id = ?1 AND source_type = ?2")?;
        let mut index_title = tx.prepare("INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
                 VALUES (?1, ?2, ?3, 0, ?4)")?;
        for lecture in &curriculum.lectures {
            if lecture.asset_type == LectureAssetType::CodingExercise && coding_counts[&lecture.id] == 1 {
                legacy.execute(params![account_id, course_id, lecture.id, lecture.remote_class])?;
            }
            let section_id = section_ids.get(&lecture.section_id)
                .ok_or_else(|| AppError::Sync("Curriculum item has no parent section.".into()))?;
            let protected = course_drm || lecture.is_drm_protected;
            let cache = if protected { None } else { lecture.stream_url_cache.as_deref() };
            let id: i64 = save_lecture.query_row(params![section_id, course_id, account_id,
                lecture.object_index, lecture.title, lecture.asset_type.as_db_str(), lecture.duration_sec,
                protected, cache, lecture.attachments_json, lecture.id, lecture.remote_class,
            ], |row| row.get(0))?;
            remove_title.execute(params![id, TITLE_SOURCE_TYPE])?;
            index_title.execute(params![TITLE_SOURCE_TYPE, course_id, id, lecture.title])?;
        }
        Ok(curriculum.lectures.len())
    })
}
