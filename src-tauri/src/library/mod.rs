use std::collections::{HashMap, HashSet};

use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CourseSortBy {
    #[default]
    LastAccessed,
    Title,
    DurationAsc,
    DurationDesc,
    RatingDesc,
    CompletionDesc,
    RoadmapOrder,
}

impl CourseSortBy {
    const fn order_by_clause(self) -> &'static str {
        match self {
            Self::LastAccessed => {
                "c.last_accessed_at IS NULL ASC, c.last_accessed_at DESC, c.title COLLATE NOCASE ASC, c.id ASC"
            }
            Self::Title => "c.title COLLATE NOCASE ASC, c.id ASC",
            Self::DurationAsc => "c.total_duration_sec ASC, c.title COLLATE NOCASE ASC, c.id ASC",
            Self::DurationDesc => "c.total_duration_sec DESC, c.title COLLATE NOCASE ASC, c.id ASC",
            Self::RatingDesc => "c.avg_rating DESC, c.title COLLATE NOCASE ASC, c.id ASC",
            Self::CompletionDesc => {
                "c.completion_ratio DESC, c.title COLLATE NOCASE ASC, c.id ASC"
            }
            Self::RoadmapOrder => {
                "c.roadmap_order IS NULL ASC, c.roadmap_order ASC, c.title COLLATE NOCASE ASC, c.id ASC"
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CourseFilterDto {
    pub account_id: Option<String>,
    pub search: Option<String>,
    pub drm_only: Option<bool>,
    pub offline_only: Option<bool>,
    pub min_rating: Option<f64>,
    pub sort_by: Option<CourseSortBy>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CourseSummaryDto {
    pub id: i64,
    pub account_id: String,
    pub title: String,
    pub instructor_name: Option<String>,
    pub thumbnail_url: Option<String>,
    pub total_duration_sec: i64,
    pub avg_rating: f64,
    pub completion_ratio: f64,
    pub is_drm_flagged: bool,
    pub local_vault_encrypted: bool,
    pub local_storage_path: Option<String>,
    pub roadmap_order: Option<i64>,
    pub last_accessed_at: Option<i64>,
    pub total_lectures: i64,
    pub completed_lectures: i64,
    pub offline_lectures: i64,
    pub missing_files_count: i64,
    pub is_listed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LectureRowDto {
    pub id: i64,
    pub section_id: i64,
    pub course_id: i64,
    pub account_id: String,
    pub object_index: i64,
    pub title: String,
    pub asset_type: String,
    pub duration_sec: i64,
    pub last_position_sec: i64,
    pub is_completed: bool,
    pub is_drm_protected: bool,
    pub offline_status: String,
    pub local_video_path: Option<String>,
    pub is_listed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionCurriculumDto {
    pub id: i64,
    pub course_id: i64,
    pub account_id: String,
    pub object_index: i64,
    pub title: String,
    pub is_pruned: bool,
    pub is_listed: bool,
    pub lectures: Vec<LectureRowDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CourseCurriculumDto {
    pub course: CourseSummaryDto,
    pub sections: Vec<SectionCurriculumDto>,
}

const COURSE_SUMMARY_SELECT: &str = "
    SELECT
        c.id,
        c.account_id,
        c.title,
        c.instructor_name,
        c.thumbnail_url,
        c.total_duration_sec,
        c.avg_rating,
        c.completion_ratio,
        c.is_drm_flagged,
        c.local_vault_encrypted,
        c.local_storage_path,
        c.roadmap_order,
        c.last_accessed_at,
        COALESCE(agg.total_lectures, 0) AS total_lectures,
        COALESCE(agg.completed_lectures, 0) AS completed_lectures,
        COALESCE(agg.offline_lectures, 0) AS offline_lectures,
        COALESCE(agg.missing_files_count, 0) AS missing_files_count,
        c.is_listed
    FROM courses c
    LEFT JOIN (
        SELECT
            course_id,
            account_id,
            COUNT(*) AS total_lectures,
            COALESCE(SUM(CASE WHEN is_completed != 0 THEN 1 ELSE 0 END), 0) AS completed_lectures,
            COALESCE(SUM(CASE WHEN offline_status = 'complete' THEN 1 ELSE 0 END), 0) AS offline_lectures,
            COALESCE(SUM(CASE WHEN offline_status = 'missing_files' THEN 1 ELSE 0 END), 0) AS missing_files_count
        FROM lectures
        GROUP BY course_id, account_id
    ) agg ON agg.course_id = c.id AND agg.account_id = c.account_id
";

fn map_course_summary_row(row: &Row<'_>) -> rusqlite::Result<CourseSummaryDto> {
    let is_drm_flagged: i64 = row.get(8)?;
    let local_vault_encrypted: i64 = row.get(9)?;
    Ok(CourseSummaryDto {
        id: row.get(0)?,
        account_id: row.get(1)?,
        title: row.get(2)?,
        instructor_name: row.get(3)?,
        thumbnail_url: row.get(4)?,
        total_duration_sec: row.get(5)?,
        avg_rating: row.get(6)?,
        completion_ratio: row.get(7)?,
        is_drm_flagged: is_drm_flagged != 0,
        local_vault_encrypted: local_vault_encrypted != 0,
        local_storage_path: row.get(10)?,
        roadmap_order: row.get(11)?,
        last_accessed_at: row.get(12)?,
        total_lectures: row.get(13)?,
        completed_lectures: row.get(14)?,
        offline_lectures: row.get(15)?,
        missing_files_count: row.get(16)?,
        is_listed: row.get(17)?,
    })
}

fn escape_like_pattern(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('%');
    for ch in raw.to_lowercase().chars() {
        match ch {
            '%' | '_' | '\\' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            other => escaped.push(other),
        }
    }
    escaped.push('%');
    escaped
}

fn normalize_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn require_account_id(account_id: &str) -> AppResult<String> {
    let trimmed = account_id.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "account_id must not be empty".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn require_positive_id(label: &str, value: i64) -> AppResult<i64> {
    if value <= 0 {
        return Err(AppError::InvalidInput(format!(
            "{label} must be positive, got {value}"
        )));
    }
    Ok(value)
}

pub fn query_courses_in_db(
    db: &Database,
    filter: &CourseFilterDto,
) -> AppResult<Vec<CourseSummaryDto>> {
    if let Some(min_rating) = filter.min_rating {
        if !min_rating.is_finite() || !(0.0..=5.0).contains(&min_rating) {
            return Err(AppError::InvalidInput(format!(
                "min_rating must be between 0.0 and 5.0, got {min_rating}"
            )));
        }
    }

    let account_id = normalize_non_empty(filter.account_id.as_deref());
    let search_pattern =
        normalize_non_empty(filter.search.as_deref()).map(|s| escape_like_pattern(&s));
    let drm_only = i64::from(filter.drm_only.unwrap_or(false));
    let offline_only = i64::from(filter.offline_only.unwrap_or(false));
    let sort_clause = filter.sort_by.unwrap_or_default().order_by_clause();
    let limit = filter.limit.map(i64::from).unwrap_or(-1);
    let offset = filter.offset.map(i64::from).unwrap_or(0);

    let sql = format!(
        "{COURSE_SUMMARY_SELECT}
         WHERE (?1 IS NULL OR c.account_id = ?1)
           AND (?2 IS NULL
                OR LOWER(c.title) LIKE ?2 ESCAPE '\\'
                OR LOWER(COALESCE(c.instructor_name, '')) LIKE ?2 ESCAPE '\\')
           AND (?3 = 0 OR c.is_drm_flagged != 0)
           AND (?4 = 0 OR COALESCE(agg.offline_lectures, 0) > 0)
           AND (?5 IS NULL OR c.avg_rating >= ?5)
         ORDER BY {sort_clause}
         LIMIT ?6 OFFSET ?7"
    );

    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![
                account_id,
                search_pattern,
                drm_only,
                offline_only,
                filter.min_rating,
                limit,
                offset,
            ],
            map_course_summary_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn get_course_curriculum_in_db(
    db: &Database,
    course_id: i64,
    account_id: &str,
) -> AppResult<CourseCurriculumDto> {
    let course_id = require_positive_id("course_id", course_id)?;
    let account_id = require_account_id(account_id)?;

    let summary_sql = format!(
        "{COURSE_SUMMARY_SELECT}
         WHERE c.id = ?1 AND c.account_id = ?2"
    );

    db.with_conn(|conn| {
        let course = conn
            .query_row(
                &summary_sql,
                params![course_id, account_id],
                map_course_summary_row,
            )
            .optional()?
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "course {course_id} not found for account '{account_id}'"
                ))
            })?;

        let mut lecture_stmt = conn.prepare(
            "SELECT
                id,
                section_id,
                course_id,
                account_id,
                object_index,
                title,
                asset_type,
                duration_sec,
                last_position_sec,
                is_completed,
                is_drm_protected,
                offline_status,
                local_video_path,
                is_listed
             FROM lectures
             WHERE course_id = ?1 AND account_id = ?2
             ORDER BY section_id ASC, object_index ASC, id ASC",
        )?;

        let lecture_rows = lecture_stmt.query_map(params![course_id, account_id], |row| {
            let is_completed: i64 = row.get(9)?;
            let is_drm_protected: i64 = row.get(10)?;
            Ok(LectureRowDto {
                id: row.get(0)?,
                section_id: row.get(1)?,
                course_id: row.get(2)?,
                account_id: row.get(3)?,
                object_index: row.get(4)?,
                title: row.get(5)?,
                asset_type: row.get(6)?,
                duration_sec: row.get(7)?,
                last_position_sec: row.get(8)?,
                is_completed: is_completed != 0,
                is_drm_protected: is_drm_protected != 0,
                offline_status: row.get(11)?,
                local_video_path: row.get(12)?,
                is_listed: row.get(13)?,
            })
        })?;

        let mut lectures_by_section: HashMap<i64, Vec<LectureRowDto>> = HashMap::new();
        for lecture in lecture_rows {
            let lecture = lecture?;
            lectures_by_section
                .entry(lecture.section_id)
                .or_default()
                .push(lecture);
        }

        let mut section_stmt = conn.prepare(
            "SELECT id, course_id, account_id, object_index, title, is_pruned, is_listed
             FROM sections
             WHERE course_id = ?1 AND account_id = ?2
             ORDER BY object_index ASC, id ASC",
        )?;

        let section_rows = section_stmt.query_map(params![course_id, account_id], |row| {
            let id: i64 = row.get(0)?;
            let is_pruned: i64 = row.get(5)?;
            Ok(SectionCurriculumDto {
                id,
                course_id: row.get(1)?,
                account_id: row.get(2)?,
                object_index: row.get(3)?,
                title: row.get(4)?,
                is_pruned: is_pruned != 0,
                is_listed: row.get(6)?,
                lectures: lectures_by_section.remove(&id).unwrap_or_default(),
            })
        })?;

        let sections = section_rows.collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(CourseCurriculumDto { course, sections })
    })
}

fn resolve_handoff_lecture_in_db(
    db: &Database,
    account_id: &str,
    remote_id: i64,
) -> AppResult<Option<i64>> {
    let account_id = require_account_id(account_id)?;
    let remote_id = require_positive_id("remote_id", remote_id)?;

    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id FROM lectures
             WHERE account_id = ?1 AND COALESCE(remote_id, id) = ?2
               AND (remote_class = 'lecture' OR remote_class IS NULL)
             LIMIT 2",
        )?;
        let mut rows = stmt.query(params![account_id, remote_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let id = row.get(0)?;
        Ok(if rows.next()?.is_some() {
            None
        } else {
            Some(id)
        })
    })
}

pub fn toggle_section_pruned_in_db(db: &Database, section_id: i64, pruned: bool) -> AppResult<f64> {
    if section_id == 0 {
        return Err(AppError::InvalidInput(
            "section_id must not be zero".to_string(),
        ));
    }

    db.with_tx(|tx| {
        let owner: Option<(i64, String)> = tx
            .query_row(
                "SELECT course_id, account_id FROM sections WHERE id = ?1",
                params![section_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let (course_id, account_id) =
            owner.ok_or_else(|| AppError::NotFound(format!("section {section_id} not found")))?;

        tx.execute(
            "UPDATE sections SET is_pruned = ?1 WHERE id = ?2",
            params![i64::from(pruned), section_id],
        )?;

        let (total_non_pruned, completed_non_pruned): (i64, i64) = tx.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN l.is_completed != 0 THEN 1 ELSE 0 END), 0)
             FROM lectures l
             INNER JOIN sections s ON s.id = l.section_id
             WHERE l.course_id = ?1
               AND l.account_id = ?2
               AND s.is_pruned = 0",
            params![course_id, account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let completion_ratio = if total_non_pruned > 0 {
            (completed_non_pruned as f64) / (total_non_pruned as f64)
        } else {
            0.0
        };

        tx.execute(
            "UPDATE courses
             SET completion_ratio = ?1
             WHERE id = ?2 AND account_id = ?3",
            params![completion_ratio, course_id, account_id],
        )?;

        Ok(completion_ratio)
    })
}

pub fn reset_course_progress_in_db(
    db: &Database,
    course_id: i64,
    account_id: &str,
) -> AppResult<()> {
    let course_id = require_positive_id("course_id", course_id)?;
    let account_id = require_account_id(account_id)?;

    db.with_tx(|tx| {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM courses WHERE id = ?1 AND account_id = ?2)",
            params![course_id, account_id],
            |row| row.get(0),
        )?;

        if !exists {
            return Err(AppError::NotFound(format!(
                "course {course_id} not found for account '{account_id}'"
            )));
        }

        tx.execute(
            "UPDATE lectures
             SET last_position_sec = 0,
                 is_completed = 0
             WHERE course_id = ?1 AND account_id = ?2",
            params![course_id, account_id],
        )?;

        tx.execute(
            "UPDATE courses
             SET completion_ratio = 0.0
             WHERE id = ?1 AND account_id = ?2",
            params![course_id, account_id],
        )?;

        Ok(())
    })
}

pub fn update_roadmap_order_in_db(
    db: &Database,
    account_id: &str,
    ordered_course_ids: &[i64],
) -> AppResult<()> {
    let account_id = require_account_id(account_id)?;

    let mut seen = HashSet::with_capacity(ordered_course_ids.len());
    let mut deduped = Vec::with_capacity(ordered_course_ids.len());
    for &course_id in ordered_course_ids {
        require_positive_id("course_id", course_id)?;
        if seen.insert(course_id) {
            deduped.push(course_id);
        }
    }

    db.with_tx(|tx| {
        let account_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ?1)",
            params![account_id],
            |row| row.get(0),
        )?;

        if !account_exists {
            return Err(AppError::NotFound(format!(
                "account '{account_id}' not found"
            )));
        }

        tx.execute(
            "UPDATE courses SET roadmap_order = NULL WHERE account_id = ?1",
            params![account_id],
        )?;

        let mut stmt = tx.prepare(
            "UPDATE courses
             SET roadmap_order = ?1
             WHERE id = ?2 AND account_id = ?3",
        )?;

        for (index, course_id) in deduped.iter().enumerate() {
            let rank = i64::try_from(index + 1).map_err(|_| {
                AppError::InvalidInput("roadmap order exceeds supported length".to_string())
            })?;
            stmt.execute(params![rank, course_id, account_id])?;
        }

        Ok(())
    })
}

#[tauri::command]
pub async fn query_courses(
    state: tauri::State<'_, AppState>,
    filter: CourseFilterDto,
) -> AppResult<Vec<CourseSummaryDto>> {
    query_courses_in_db(&state.db, &filter)
}

#[tauri::command]
pub async fn get_course_curriculum(
    state: tauri::State<'_, AppState>,
    course_id: i64,
    account_id: String,
) -> AppResult<CourseCurriculumDto> {
    get_course_curriculum_in_db(&state.db, course_id, &account_id)
}

#[tauri::command]
pub async fn resolve_handoff_lecture(
    state: tauri::State<'_, AppState>,
    account_id: String,
    remote_id: i64,
) -> AppResult<Option<i64>> {
    resolve_handoff_lecture_in_db(&state.db, &account_id, remote_id)
}

#[tauri::command]
pub async fn toggle_section_pruned(
    state: tauri::State<'_, AppState>,
    section_id: i64,
    pruned: bool,
) -> AppResult<f64> {
    toggle_section_pruned_in_db(&state.db, section_id, pruned)
}

#[tauri::command]
pub async fn reset_course_progress(
    state: tauri::State<'_, AppState>,
    course_id: i64,
    account_id: String,
) -> AppResult<()> {
    reset_course_progress_in_db(&state.db, course_id, &account_id)
}

#[tauri::command]
pub async fn update_roadmap_order(
    state: tauri::State<'_, AppState>,
    account_id: String,
    ordered_course_ids: Vec<i64>,
) -> AppResult<()> {
    update_roadmap_order_in_db(&state.db, &account_id, &ordered_course_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_account(db: &Database, account_id: &str) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES (?1, ?2, 'personal', 'www', ?3)",
                params![account_id, format!("Account {account_id}"), format!("key-{account_id}")],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn query_courses_handles_320_courses_with_filtering_sorting_and_pagination() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-main");
        seed_account(&db, "acc-work");

        db.with_tx(|tx| {
            for i in 1..=320_i64 {
                let account_id = if i <= 300 { "acc-main" } else { "acc-work" };
                let title = if i % 25 == 0 {
                    format!("Rust 100% Systems Course #{i:03}")
                } else {
                    format!("TypeScript Engineering #{i:03}")
                };
                let instructor = if i % 10 == 0 {
                    "Ada Lovelace"
                } else {
                    "Grace Hopper"
                };
                let duration_sec = i * 600;
                let avg_rating = 3.5 + ((i % 16) as f64) * 0.1;
                let completion_ratio = ((i % 11) as f64) / 10.0;
                let is_drm_flagged = i64::from(i % 4 == 0);
                let local_vault_encrypted = i64::from(i % 7 == 0);
                let roadmap_order = if i <= 5 { Some(6 - i) } else { None };
                let last_accessed_at = if i <= 200 { Some(1_700_000_000 + i) } else { None };

                tx.execute(
                    "INSERT INTO courses (
                        id, account_id, title, instructor_name, total_duration_sec,
                        avg_rating, completion_ratio, is_drm_flagged, local_vault_encrypted,
                        roadmap_order, last_accessed_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        i,
                        account_id,
                        title,
                        instructor,
                        duration_sec,
                        avg_rating,
                        completion_ratio,
                        is_drm_flagged,
                        local_vault_encrypted,
                        roadmap_order,
                        last_accessed_at,
                    ],
                )?;

                let section_id = i * 10;
                tx.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                     VALUES (?1, ?2, ?3, 1, 'Intro', 0)",
                    params![section_id, i, account_id],
                )?;

                let offline_status = if i % 3 == 0 {
                    "complete"
                } else if i % 5 == 0 {
                    "missing_files"
                } else {
                    "none"
                };
                let lecture_id = i * 100 + 1;
                tx.execute(
                    "INSERT INTO lectures (
                        id, section_id, course_id, account_id, object_index, title,
                        asset_type, duration_sec, last_position_sec, is_completed,
                        is_drm_protected, offline_status
                     ) VALUES (?1, ?2, ?3, ?4, 1, 'Lesson 1', 'Video', 600, 120, ?5, ?6, ?7)",
                    params![
                        lecture_id,
                        section_id,
                        i,
                        account_id,
                        i64::from(i % 2 == 0),
                        is_drm_flagged,
                        offline_status,
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();

        let all = query_courses_in_db(&db, &CourseFilterDto::default()).unwrap();
        assert_eq!(all.len(), 320);
        assert_eq!(all[0].id, 200);

        let main_only = query_courses_in_db(
            &db,
            &CourseFilterDto {
                account_id: Some("acc-main".to_string()),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        assert_eq!(main_only.len(), 300);

        let literal_percent_search = query_courses_in_db(
            &db,
            &CourseFilterDto {
                search: Some("100%".to_string()),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        assert_eq!(literal_percent_search.len(), 12);
        assert!(literal_percent_search
            .iter()
            .all(|c| c.title.contains("100%")));

        let drm_and_offline = query_courses_in_db(
            &db,
            &CourseFilterDto {
                drm_only: Some(true),
                offline_only: Some(true),
                min_rating: Some(4.5),
                sort_by: Some(CourseSortBy::DurationDesc),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        assert!(!drm_and_offline.is_empty());
        assert!(drm_and_offline
            .iter()
            .all(|c| c.is_drm_flagged && c.offline_lectures > 0 && c.avg_rating >= 4.5));
        for pair in drm_and_offline.windows(2) {
            assert!(pair[0].total_duration_sec >= pair[1].total_duration_sec);
        }

        let roadmap_sorted = query_courses_in_db(
            &db,
            &CourseFilterDto {
                account_id: Some("acc-main".to_string()),
                sort_by: Some(CourseSortBy::RoadmapOrder),
                limit: Some(6),
                offset: Some(0),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        let top_ids: Vec<i64> = roadmap_sorted.iter().map(|c| c.id).collect();
        assert_eq!(&top_ids[..5], &[5, 4, 3, 2, 1]);
        assert!(roadmap_sorted[5].roadmap_order.is_none());

        let page_two = query_courses_in_db(
            &db,
            &CourseFilterDto {
                sort_by: Some(CourseSortBy::DurationAsc),
                limit: Some(10),
                offset: Some(10),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        assert_eq!(page_two.len(), 10);
        assert_eq!(page_two[0].id, 11);
        assert_eq!(page_two[9].id, 20);

        let missing_course = all.iter().find(|c| c.id == 5).unwrap();
        assert_eq!(missing_course.missing_files_count, 1);
    }

    #[test]
    fn retained_rows_remain_in_the_library_with_their_listing_status() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-a");
        db.with_conn(|conn| {
            conn.execute_batch(
                "INSERT INTO courses (id, account_id, title, is_listed)
                 VALUES (1, 'acc-a', 'Retained course', 0);
                 INSERT INTO sections (id, course_id, account_id, object_index, title, is_listed)
                 VALUES (20, 1, 'acc-a', 1, 'Retained section', 0),
                        (30, 1, 'acc-a', 2, 'Listed section', 1);
                 INSERT INTO lectures (
                     id, section_id, course_id, account_id, object_index, title,
                     asset_type, offline_status, local_video_path, is_listed
                 ) VALUES (80, 20, 1, 'acc-a', 1, 'Retained lecture', 'Video', 'complete', '80.mp4', 0),
                          (90, 30, 1, 'acc-a', 1, 'Listed lecture', 'Video', 'none', NULL, 1);",
            )?;
            Ok(())
        })
        .unwrap();

        let summaries = query_courses_in_db(
            &db,
            &CourseFilterDto {
                account_id: Some("acc-a".into()),
                offline_only: Some(true),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();
        let curriculum = get_course_curriculum_in_db(&db, 1, "acc-a").unwrap();
        assert_eq!(
            summaries.as_slice(),
            std::slice::from_ref(&curriculum.course)
        );
        assert!(!curriculum.course.is_listed);
        let [retained, listed] = curriculum.sections.as_slice() else {
            panic!("expected both retained and listed sections");
        };
        assert!(!retained.is_listed);
        assert!(listed.is_listed);
        assert_eq!(
            (
                retained.lectures[0].id,
                retained.lectures[0].is_listed,
                retained.lectures[0].local_video_path.as_deref(),
            ),
            (80, false, Some("80.mp4"))
        );
        assert!(listed.lectures[0].is_listed);
    }

    #[test]
    fn resolves_handoff_only_to_a_unique_lecture_in_the_active_account() {
        let db = Database::open_in_memory().unwrap();
        for account_id in ["acc-a", "acc-b", "acc-c"] {
            seed_account(&db, account_id);
        }

        db.with_conn(|conn| {
            conn.execute_batch(
                "INSERT INTO courses (id, account_id, title)
                 VALUES (1, 'acc-a', 'First'), (1, 'acc-b', 'Second'), (2, 'acc-a', 'Third');
                 INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (10, 1, 'acc-a', 1, 'Chapter'), (20, 1, 'acc-b', 1, 'Chapter'),
                        (30, 2, 'acc-a', 1, 'Chapter');
                 INSERT INTO lectures (
                     id, section_id, course_id, account_id, object_index, title,
                     asset_type, remote_id, remote_class, is_listed
                 ) VALUES (100, 10, 1, 'acc-a', 1, 'Lecture', 'Video', 500, 'lecture', 0),
                          (500, 10, 1, 'acc-a', 2, 'Quiz', 'Quiz', 500, 'quiz', 1),
                          (200, 20, 1, 'acc-b', 1, 'Lecture', 'Article', 500, 'lecture', 1),
                          (201, 20, 1, 'acc-b', 2, 'Legacy coding', 'CodingExercise', NULL, NULL, 1),
                          (202, 20, 1, 'acc-b', 3, 'Practice', 'CodingExercise', 600, 'practice', 1);",
            )?;
            Ok(())
        })
        .unwrap();

        let resolve = |account_id, remote_id| {
            resolve_handoff_lecture_in_db(&db, account_id, remote_id).unwrap()
        };
        assert_eq!(resolve("acc-a", 500), Some(100));
        assert_eq!(resolve("acc-b", 500), Some(200));
        assert_eq!(resolve("acc-c", 500), None);
        assert_eq!(resolve("acc-a", 100), None); // A local ID cannot override a known remote ID.
        assert_eq!(resolve("acc-b", 201), Some(201));
        assert_eq!(resolve("acc-a", 201), None);
        assert_eq!(resolve("acc-b", 600), None);
        assert_eq!(
            resolve_handoff_lecture_in_db(&db, "acc-a", 0)
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );

        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO lectures (
                     id, section_id, course_id, account_id, object_index, title,
                     asset_type, remote_id, remote_class
                 ) VALUES (300, 30, 2, 'acc-a', 1, 'Another lecture', 'Video', 500, 'lecture')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(resolve("acc-a", 500), None);
        assert_eq!(resolve("acc-b", 500), Some(200));
    }

    #[test]
    fn toggle_section_pruned_recalculates_completion_ratio_transactionally() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-1");

        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO courses (id, account_id, title, completion_ratio)
                 VALUES (10, 'acc-1', 'Systems Rust', 0.5)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                 VALUES (101, 10, 'acc-1', 1, 'Core', 0),
                        (-102, 10, 'acc-1', 2, 'General', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, is_completed)
                 VALUES (1001, 101, 10, 'acc-1', 1, 'Ownership', 'Video', 300, 1),
                        (1002, 101, 10, 'acc-1', 2, 'Borrowing', 'Video', 300, 1),
                        (1003, -102, 10, 'acc-1', 1, 'Old Tooling', 'Video', 300, 0),
                        (1004, -102, 10, 'acc-1', 2, 'Deprecated API', 'Video', 300, 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let ratio_after_prune = toggle_section_pruned_in_db(&db, -102, true).unwrap();
        assert!((ratio_after_prune - 1.0).abs() < f64::EPSILON);

        let curriculum = get_course_curriculum_in_db(&db, 10, "acc-1").unwrap();
        assert!((curriculum.course.completion_ratio - 1.0).abs() < f64::EPSILON);
        assert_eq!(curriculum.sections.len(), 2);
        assert!(!curriculum.sections[0].is_pruned);
        assert!(curriculum.sections[1].is_pruned);

        let ratio_all_pruned = toggle_section_pruned_in_db(&db, 101, true).unwrap();
        assert!((ratio_all_pruned - 0.0).abs() < f64::EPSILON);

        let ratio_restored = toggle_section_pruned_in_db(&db, 101, false).unwrap();
        assert!((ratio_restored - 1.0).abs() < f64::EPSILON);

        let ratio_both_active = toggle_section_pruned_in_db(&db, -102, false).unwrap();
        assert!((ratio_both_active - 0.5).abs() < f64::EPSILON);

        let missing_err = toggle_section_pruned_in_db(&db, -9999, true).unwrap_err();
        assert_eq!(missing_err.code(), "NOT_FOUND");
        let zero_err = toggle_section_pruned_in_db(&db, 0, true).unwrap_err();
        assert_eq!(zero_err.code(), "INVALID_INPUT");
    }

    #[test]
    fn reset_course_progress_clears_only_target_course_and_account() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-1");
        seed_account(&db, "acc-2");

        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO courses (id, account_id, title, completion_ratio)
                 VALUES (42, 'acc-1', 'Async Rust', 1.0),
                        (42, 'acc-2', 'Async Rust', 1.0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (201, 42, 'acc-1', 1, 'Tokio'),
                        (202, 42, 'acc-2', 1, 'Tokio')",
                [],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, last_position_sec, is_completed)
                 VALUES (2001, 201, 42, 'acc-1', 1, 'Tasks', 'Video', 600, 580, 1),
                        (2002, 201, 42, 'acc-1', 2, 'Channels', 'Video', 500, 250, 0),
                        (2003, 202, 42, 'acc-2', 1, 'Tasks', 'Video', 600, 580, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        reset_course_progress_in_db(&db, 42, "acc-1").unwrap();

        let reset_curr = get_course_curriculum_in_db(&db, 42, "acc-1").unwrap();
        assert!((reset_curr.course.completion_ratio - 0.0).abs() < f64::EPSILON);
        assert_eq!(reset_curr.course.completed_lectures, 0);
        for lecture in &reset_curr.sections[0].lectures {
            assert_eq!(lecture.last_position_sec, 0);
            assert!(!lecture.is_completed);
        }

        let untouched_curr = get_course_curriculum_in_db(&db, 42, "acc-2").unwrap();
        assert!((untouched_curr.course.completion_ratio - 1.0).abs() < f64::EPSILON);
        assert_eq!(
            untouched_curr.sections[0].lectures[0].last_position_sec,
            580
        );
        assert!(untouched_curr.sections[0].lectures[0].is_completed);
    }

    #[test]
    fn update_roadmap_order_persists_ranks_and_clears_unlisted_courses() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-roadmap");

        db.with_tx(|tx| {
            for (id, title) in [(1, "Alpha"), (2, "Beta"), (3, "Gamma"), (4, "Delta")] {
                tx.execute(
                    "INSERT INTO courses (id, account_id, title, roadmap_order)
                     VALUES (?1, 'acc-roadmap', ?2, ?1)",
                    params![id, title],
                )?;
            }
            Ok(())
        })
        .unwrap();

        update_roadmap_order_in_db(&db, "acc-roadmap", &[3, 1, 3, 4]).unwrap();

        let ordered = query_courses_in_db(
            &db,
            &CourseFilterDto {
                account_id: Some("acc-roadmap".to_string()),
                sort_by: Some(CourseSortBy::RoadmapOrder),
                ..CourseFilterDto::default()
            },
        )
        .unwrap();

        let ranks: Vec<(i64, Option<i64>)> = ordered
            .iter()
            .map(|course| (course.id, course.roadmap_order))
            .collect();
        assert_eq!(
            ranks,
            vec![(3, Some(1)), (1, Some(2)), (4, Some(3)), (2, None)]
        );
    }
}
