use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Datelike, Local, NaiveDate};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const MIN_HEATMAP_YEAR: i32 = 2000;
pub const MAX_HEATMAP_YEAR: i32 = 2100;

const MAX_HIGHLIGHTS_PER_COURSE: i64 = 5;
const MAX_HIGHLIGHT_CHARS: usize = 140;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudyHeatmapDayDto {
    pub day_iso: String,
    pub watched_seconds: i64,
    pub pomodoros_completed: i64,
    pub intensity_level: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudyHeatmapDto {
    pub year: i32,
    pub total_watched_seconds: i64,
    pub total_pomodoros: i64,
    pub active_days: usize,
    pub longest_streak_days: usize,
    pub current_streak_days: usize,
    pub days: Vec<StudyHeatmapDayDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioExportDto {
    pub markdown: String,
    pub courses_included: usize,
    pub total_watched_seconds: i64,
    pub total_completed_lectures: i64,
    pub saved_path: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct PortfolioTotals {
    completed_courses_count: usize,
    total_watched_seconds: i64,
    total_completed_lectures: i64,
    total_lectures: i64,
    total_pomodoros: i64,
    total_notes: i64,
}

#[derive(Debug, Clone)]
struct PortfolioCourseRow {
    course_id: i64,
    title: String,
    instructor_name: Option<String>,
    total_duration_sec: i64,
    completion_ratio: f64,
    total_lectures: i64,
    completed_lectures: i64,
    lectures_duration_sec: i64,
    watched_seconds: i64,
    pomodoros_completed: i64,
    notes_count: i64,
    highlights: Vec<String>,
}

pub fn compute_intensity_level(watched_seconds: i64) -> u8 {
    if watched_seconds <= 0 {
        0
    } else if watched_seconds < 900 {
        1
    } else if watched_seconds < 2700 {
        2
    } else if watched_seconds < 5400 {
        3
    } else {
        4
    }
}

pub fn format_hms(total_seconds: i64) -> String {
    let clamped = total_seconds.max(0);
    let hours = clamped / 3600;
    let minutes = (clamped % 3600) / 60;
    let seconds = clamped % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn format_course_duration(total_seconds: i64) -> String {
    let clamped = total_seconds.max(0);
    if clamped == 0 {
        return "0m".to_string();
    }
    let total_minutes = (clamped + 30) / 60;
    if total_minutes < 1 {
        return "<1m".to_string();
    }
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if hours == 0 {
        format!("{minutes}m")
    } else if minutes == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {minutes}m")
    }
}

fn normalize_completion_percent(
    completion_ratio: f64,
    completed_lectures: i64,
    total_lectures: i64,
) -> f64 {
    let from_ratio = if completion_ratio.is_finite() && completion_ratio > 0.0 {
        let pct = if completion_ratio > 1.0 {
            completion_ratio
        } else {
            completion_ratio * 100.0
        };
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    };

    if total_lectures > 0 {
        let from_lectures =
            ((completed_lectures.max(0) as f64 / total_lectures as f64) * 100.0).clamp(0.0, 100.0);
        from_ratio.max(from_lectures)
    } else {
        from_ratio
    }
}

fn sanitize_highlight_line(raw: &str) -> Option<String> {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .trim_start_matches(['#', '-', '*', '>', ' '])
        .trim();

    if first_line.is_empty() {
        return None;
    }

    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_HIGHLIGHT_CHARS {
        Some(collapsed)
    } else {
        let truncated: String = collapsed.chars().take(MAX_HIGHLIGHT_CHARS - 3).collect();
        Some(format!("{truncated}..."))
    }
}

pub fn get_study_heatmap_in_db(
    db: &Database,
    year: i32,
    reference_today: NaiveDate,
) -> AppResult<StudyHeatmapDto> {
    if !(MIN_HEATMAP_YEAR..=MAX_HEATMAP_YEAR).contains(&year) {
        return Err(AppError::InvalidInput(format!(
            "year must be between {MIN_HEATMAP_YEAR} and {MAX_HEATMAP_YEAR}, got {year}"
        )));
    }

    let start_date = NaiveDate::from_ymd_opt(year, 1, 1)
        .ok_or_else(|| AppError::InvalidInput(format!("invalid heatmap start year: {year}")))?;
    let end_date = NaiveDate::from_ymd_opt(year, 12, 31)
        .ok_or_else(|| AppError::InvalidInput(format!("invalid heatmap end year: {year}")))?;

    let start_iso = format!("{year:04}-01-01");
    let end_iso = format!("{year:04}-12-31");

    let aggregated: HashMap<String, (i64, i64)> = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT day_iso,
                    COALESCE(SUM(watched_seconds), 0) AS watched_seconds,
                    COALESCE(SUM(pomodoros_completed), 0) AS pomodoros_completed
             FROM study_sessions
             WHERE day_iso >= ?1 AND day_iso <= ?2
             GROUP BY day_iso
             ORDER BY day_iso ASC",
        )?;

        let rows = stmt.query_map(params![start_iso, end_iso], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, i64>(1)?, row.get::<_, i64>(2)?),
            ))
        })?;

        let mut map = HashMap::new();
        for entry in rows {
            let (day_iso, totals) = entry?;
            map.insert(day_iso, totals);
        }
        Ok(map)
    })?;

    let mut days = Vec::with_capacity(366);
    let mut active_dates = HashSet::new();
    let mut total_watched_seconds: i64 = 0;
    let mut total_pomodoros: i64 = 0;
    let mut active_days: usize = 0;
    let mut longest_streak_days: usize = 0;
    let mut running_streak: usize = 0;

    let mut cursor = Some(start_date);
    while let Some(date) = cursor {
        if date > end_date {
            break;
        }
        let day_iso = date.format("%Y-%m-%d").to_string();
        let (watched_raw, pomodoros_raw) = aggregated.get(&day_iso).copied().unwrap_or((0, 0));
        let watched_seconds = watched_raw.max(0);
        let pomodoros_completed = pomodoros_raw.max(0);
        let intensity_level = compute_intensity_level(watched_seconds);

        total_watched_seconds = total_watched_seconds.saturating_add(watched_seconds);
        total_pomodoros = total_pomodoros.saturating_add(pomodoros_completed);

        if watched_seconds > 0 || pomodoros_completed > 0 {
            active_days += 1;
            active_dates.insert(date);
            running_streak += 1;
            if running_streak > longest_streak_days {
                longest_streak_days = running_streak;
            }
        } else {
            running_streak = 0;
        }

        days.push(StudyHeatmapDayDto {
            day_iso,
            watched_seconds,
            pomodoros_completed,
            intensity_level,
        });

        cursor = date.succ_opt();
    }

    let current_streak_days =
        compute_current_streak(&active_dates, start_date, end_date, reference_today);

    Ok(StudyHeatmapDto {
        year,
        total_watched_seconds,
        total_pomodoros,
        active_days,
        longest_streak_days,
        current_streak_days,
        days,
    })
}

fn compute_current_streak(
    active_dates: &HashSet<NaiveDate>,
    start_date: NaiveDate,
    end_date: NaiveDate,
    reference_today: NaiveDate,
) -> usize {
    if reference_today < start_date {
        return 0;
    }

    let anchor = reference_today.min(end_date);
    let streak_head = if active_dates.contains(&anchor) {
        Some(anchor)
    } else if anchor == reference_today {
        anchor
            .pred_opt()
            .filter(|prev| *prev >= start_date && active_dates.contains(prev))
    } else {
        None
    };

    let mut streak = 0usize;
    let mut cursor = streak_head;
    while let Some(day) = cursor {
        if day >= start_date && active_dates.contains(&day) {
            streak += 1;
            cursor = day.pred_opt();
        } else {
            break;
        }
    }
    streak
}

pub fn record_pomodoro_completed_in_db(
    db: &Database,
    course_id: i64,
    day_iso: &str,
) -> AppResult<i64> {
    if course_id < 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be non-negative, got {course_id}"
        )));
    }
    NaiveDate::parse_from_str(day_iso, "%Y-%m-%d").map_err(|err| {
        AppError::InvalidInput(format!(
            "day_iso must be YYYY-MM-DD, got '{day_iso}': {err}"
        ))
    })?;

    db.with_tx(|tx| {
        tx.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
             VALUES (?1, ?2, 0, 1)
             ON CONFLICT(day_iso, course_id) DO UPDATE SET
                 pomodoros_completed = study_sessions.pomodoros_completed + 1",
            params![day_iso, course_id],
        )?;

        let updated_count: i64 = tx.query_row(
            "SELECT pomodoros_completed
             FROM study_sessions
             WHERE day_iso = ?1 AND course_id = ?2",
            params![day_iso, course_id],
            |row| row.get(0),
        )?;

        Ok(updated_count)
    })
}

pub fn export_portfolio_markdown_in_db(
    db: &Database,
    data_dir: &Path,
    course_ids: &[i64],
    generated_on: NaiveDate,
) -> AppResult<PortfolioExportDto> {
    if let Some(&invalid) = course_ids.iter().find(|&&id| id <= 0) {
        return Err(AppError::InvalidInput(format!(
            "course_ids must contain positive integers, got {invalid}"
        )));
    }

    let selected_set: HashSet<i64> = course_ids.iter().copied().collect();
    let filter_by_selection = !selected_set.is_empty();

    let mut rows: Vec<PortfolioCourseRow> = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT
                c.id,
                c.title,
                c.instructor_name,
                c.total_duration_sec,
                c.completion_ratio,
                COALESCE(l_agg.total_lectures, 0) AS total_lectures,
                COALESCE(l_agg.completed_lectures, 0) AS completed_lectures,
                COALESCE(l_agg.lectures_duration_sec, 0) AS lectures_duration_sec,
                COALESCE(s_agg.watched_seconds, 0) AS watched_seconds,
                COALESCE(s_agg.pomodoros_completed, 0) AS pomodoros_completed,
                COALESCE(n_agg.notes_count, 0) AS notes_count
             FROM courses c
             LEFT JOIN (
                 SELECT
                     course_id,
                     account_id,
                     COUNT(*) AS total_lectures,
                     COALESCE(SUM(CASE WHEN is_completed != 0 THEN 1 ELSE 0 END), 0) AS completed_lectures,
                     COALESCE(SUM(duration_sec), 0) AS lectures_duration_sec
                 FROM lectures
                 GROUP BY course_id, account_id
             ) l_agg ON l_agg.course_id = c.id AND l_agg.account_id = c.account_id
             LEFT JOIN (
                 SELECT
                     course_id,
                     COALESCE(SUM(watched_seconds), 0) AS watched_seconds,
                     COALESCE(SUM(pomodoros_completed), 0) AS pomodoros_completed
                 FROM study_sessions
                 GROUP BY course_id
             ) s_agg ON s_agg.course_id = c.id
             LEFT JOIN (
                 SELECT
                     course_id,
                     COUNT(*) AS notes_count
                 FROM notes
                 GROUP BY course_id
             ) n_agg ON n_agg.course_id = c.id
             ORDER BY c.completion_ratio DESC,
                      COALESCE(s_agg.watched_seconds, 0) DESC,
                      c.title COLLATE NOCASE ASC,
                      c.id ASC",
        )?;

        let mapped = stmt.query_map([], |row| {
            Ok(PortfolioCourseRow {
                course_id: row.get(0)?,
                title: row.get(1)?,
                instructor_name: row.get(2)?,
                total_duration_sec: row.get(3)?,
                completion_ratio: row.get(4)?,
                total_lectures: row.get(5)?,
                completed_lectures: row.get(6)?,
                lectures_duration_sec: row.get(7)?,
                watched_seconds: row.get(8)?,
                pomodoros_completed: row.get(9)?,
                notes_count: row.get(10)?,
                highlights: Vec::new(),
            })
        })?;

        let mut seen_course_ids = HashSet::new();
        let mut collected = Vec::new();
        for item in mapped {
            let entry = item?;
            if !seen_course_ids.insert(entry.course_id) {
                continue;
            }
            if filter_by_selection {
                if !selected_set.contains(&entry.course_id) {
                    continue;
                }
            } else {
                let is_studied = entry.completion_ratio > 0.0
                    || entry.completed_lectures > 0
                    || entry.watched_seconds > 0
                    || entry.pomodoros_completed > 0
                    || entry.notes_count > 0;
                if !is_studied {
                    continue;
                }
            }
            collected.push(entry);
        }

        let mut note_stmt = conn.prepare(
            "SELECT note_type, transcript_anchor_text, markdown_body
             FROM notes
             WHERE course_id = ?1
             ORDER BY CASE WHEN note_type = 'highlight' THEN 0 ELSE 1 END ASC,
                      updated_at DESC
             LIMIT ?2",
        )?;

        for course in &mut collected {
            let note_rows = note_stmt.query_map(
                params![course.course_id, MAX_HIGHLIGHTS_PER_COURSE],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )?;

            let mut highlights = Vec::new();
            for note_row in note_rows {
                let (note_type, anchor_text, markdown_body) = note_row?;
                let candidate = if note_type == "highlight" {
                    sanitize_highlight_line(&markdown_body)
                        .or_else(|| anchor_text.as_deref().and_then(sanitize_highlight_line))
                } else {
                    sanitize_highlight_line(&markdown_body)
                };
                if let Some(line) = candidate {
                    if !highlights.contains(&line) {
                        highlights.push(line);
                    }
                }
            }
            course.highlights = highlights;
        }

        Ok(collected)
    })?;

    if filter_by_selection {
        let order_index: HashMap<i64, usize> = course_ids
            .iter()
            .enumerate()
            .map(|(idx, &id)| (id, idx))
            .collect();
        rows.sort_by_key(|row| {
            order_index
                .get(&row.course_id)
                .copied()
                .unwrap_or(usize::MAX)
        });
    }

    let courses_included = rows.len();
    let total_watched_seconds: i64 = rows
        .iter()
        .map(|row| row.watched_seconds.max(0))
        .fold(0_i64, i64::saturating_add);
    let total_completed_lectures: i64 = rows
        .iter()
        .map(|row| row.completed_lectures.max(0))
        .fold(0_i64, i64::saturating_add);
    let total_lectures: i64 = rows
        .iter()
        .map(|row| row.total_lectures.max(0))
        .fold(0_i64, i64::saturating_add);
    let total_pomodoros: i64 = rows
        .iter()
        .map(|row| row.pomodoros_completed.max(0))
        .fold(0_i64, i64::saturating_add);
    let total_notes: i64 = rows
        .iter()
        .map(|row| row.notes_count.max(0))
        .fold(0_i64, i64::saturating_add);
    let completed_courses_count = rows
        .iter()
        .filter(|row| {
            normalize_completion_percent(
                row.completion_ratio,
                row.completed_lectures,
                row.total_lectures,
            ) >= 99.5
        })
        .count();

    let totals = PortfolioTotals {
        completed_courses_count,
        total_watched_seconds,
        total_completed_lectures,
        total_lectures,
        total_pomodoros,
        total_notes,
    };

    let markdown = render_portfolio_markdown(&rows, generated_on, totals);

    let exports_dir = data_dir.join("exports");
    std::fs::create_dir_all(&exports_dir)?;
    let output_path = exports_dir.join("lectra_portfolio.md");
    std::fs::write(&output_path, &markdown)?;

    Ok(PortfolioExportDto {
        markdown,
        courses_included,
        total_watched_seconds,
        total_completed_lectures,
        saved_path: Some(output_path.to_string_lossy().to_string()),
    })
}

fn render_portfolio_markdown(
    rows: &[PortfolioCourseRow],
    generated_on: NaiveDate,
    totals: PortfolioTotals,
) -> String {
    let mut md = String::new();
    let total_hours = (totals.total_watched_seconds.max(0) as f64) / 3600.0;

    md.push_str("# Technical Learning Portfolio\n\n");
    md.push_str(&format!(
        "Generated: {:04}-{:02}-{:02}\n\n",
        generated_on.year(),
        generated_on.month(),
        generated_on.day()
    ));

    md.push_str("## Summary\n\n");
    md.push_str(&format!("- Courses Included: {}\n", rows.len()));
    md.push_str(&format!(
        "- Completed Courses: {}\n",
        totals.completed_courses_count
    ));
    md.push_str(&format!(
        "- Total Study Time: {} ({total_hours:.1} hours)\n",
        format_hms(totals.total_watched_seconds)
    ));
    md.push_str(&format!(
        "- Completed Lectures: {} / {}\n",
        totals.total_completed_lectures, totals.total_lectures
    ));
    md.push_str(&format!(
        "- Pomodoros Completed: {}\n",
        totals.total_pomodoros
    ));
    md.push_str(&format!("- Study Notes Captured: {}\n", totals.total_notes));

    if rows.is_empty() {
        md.push_str("\n## Coursework\n\n");
        md.push_str("No studied or selected courses found.\n");
        return md;
    }

    md.push_str("\n## Coursework\n");

    for row in rows {
        let completion_pct = normalize_completion_percent(
            row.completion_ratio,
            row.completed_lectures,
            row.total_lectures,
        );
        let effective_duration = if row.total_duration_sec > 0 {
            row.total_duration_sec
        } else {
            row.lectures_duration_sec
        };

        md.push_str(&format!("\n### {}\n", row.title.trim()));
        if let Some(instructor) = row
            .instructor_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            md.push_str(&format!("- Instructor: {instructor}\n"));
        }
        md.push_str(&format!(
            "- Completion: {:.0}% ({} / {} lectures)\n",
            completion_pct.round(),
            row.completed_lectures.max(0),
            row.total_lectures.max(0)
        ));
        if effective_duration > 0 {
            md.push_str(&format!(
                "- Curriculum Duration: {}\n",
                format_course_duration(effective_duration)
            ));
        }
        md.push_str(&format!(
            "- Logged Study Time: {}\n",
            format_hms(row.watched_seconds)
        ));
        if row.pomodoros_completed > 0 {
            md.push_str(&format!(
                "- Pomodoros Completed: {}\n",
                row.pomodoros_completed
            ));
        }
        if row.notes_count > 0 {
            md.push_str(&format!("- Study Notes: {}\n", row.notes_count));
        }
        if !row.highlights.is_empty() {
            md.push_str("- Key Concepts & Highlights:\n");
            for highlight in &row.highlights {
                md.push_str(&format!("  - {highlight}\n"));
            }
        }
    }

    md
}

#[tauri::command]
pub async fn get_study_heatmap(
    state: tauri::State<'_, AppState>,
    year: i32,
) -> AppResult<StudyHeatmapDto> {
    let today = Local::now().date_naive();
    get_study_heatmap_in_db(&state.db, year, today)
}

#[tauri::command]
pub async fn export_portfolio_markdown(
    state: tauri::State<'_, AppState>,
    course_ids: Vec<i64>,
) -> AppResult<PortfolioExportDto> {
    let today = Local::now().date_naive();
    export_portfolio_markdown_in_db(&state.db, &state.data_dir, &course_ids, today)
}

#[tauri::command]
pub async fn record_pomodoro_completed(
    state: tauri::State<'_, AppState>,
    course_id: i64,
) -> AppResult<i64> {
    let day_iso = Local::now().format("%Y-%m-%d").to_string();
    record_pomodoro_completed_in_db(&state.db, course_id, &day_iso)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use uuid::Uuid;

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lectra-analytics-{label}-{}", Uuid::new_v4()))
    }

    fn seed_account(db: &Database, account_id: &str) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES (?1, 'Test Account', 'personal', 'www.udemy.com', 'lectra-test')",
                params![account_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn intensity_level_buckets_match_second_thresholds() {
        assert_eq!(compute_intensity_level(-5), 0);
        assert_eq!(compute_intensity_level(0), 0);
        assert_eq!(compute_intensity_level(1), 1);
        assert_eq!(compute_intensity_level(899), 1);
        assert_eq!(compute_intensity_level(900), 2);
        assert_eq!(compute_intensity_level(2699), 2);
        assert_eq!(compute_intensity_level(2700), 3);
        assert_eq!(compute_intensity_level(5399), 3);
        assert_eq!(compute_intensity_level(5400), 4);
        assert_eq!(compute_intensity_level(12000), 4);
    }

    #[test]
    fn study_heatmap_rejects_out_of_range_years() {
        let db = Database::open_in_memory().unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        assert!(matches!(
            get_study_heatmap_in_db(&db, 1999, today),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            get_study_heatmap_in_db(&db, 2101, today),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn study_heatmap_handles_leap_year_streaks_and_gaps() {
        let db = Database::open_in_memory().unwrap();

        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
                 VALUES
                    ('2024-02-28', 10, 600, 1),
                    ('2024-02-28', 20, 400, 0),
                    ('2024-02-29', 10, 2700, 2),
                    ('2024-03-01', 10, 5400, 3),
                    ('2024-03-02', 10, 100, 0),
                    ('2024-03-04', 10, 1200, 1),
                    ('2024-03-05', 10, 1800, 1),
                    ('2025-01-01', 10, 9999, 9)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let ref_date = NaiveDate::from_ymd_opt(2024, 3, 6).unwrap();
        let heatmap = get_study_heatmap_in_db(&db, 2024, ref_date).unwrap();

        assert_eq!(heatmap.year, 2024);
        assert_eq!(heatmap.days.len(), 366);
        assert_eq!(heatmap.total_watched_seconds, 12200);
        assert_eq!(heatmap.total_pomodoros, 8);
        assert_eq!(heatmap.active_days, 6);
        assert_eq!(heatmap.longest_streak_days, 4);
        assert_eq!(heatmap.current_streak_days, 2);

        let feb28 = heatmap
            .days
            .iter()
            .find(|d| d.day_iso == "2024-02-28")
            .unwrap();
        assert_eq!(feb28.watched_seconds, 1000);
        assert_eq!(feb28.pomodoros_completed, 1);
        assert_eq!(feb28.intensity_level, 2);

        let feb29 = heatmap
            .days
            .iter()
            .find(|d| d.day_iso == "2024-02-29")
            .unwrap();
        assert_eq!(feb29.watched_seconds, 2700);
        assert_eq!(feb29.intensity_level, 3);

        let mar01 = heatmap
            .days
            .iter()
            .find(|d| d.day_iso == "2024-03-01")
            .unwrap();
        assert_eq!(mar01.intensity_level, 4);

        let mar03 = heatmap
            .days
            .iter()
            .find(|d| d.day_iso == "2024-03-03")
            .unwrap();
        assert_eq!(mar03.watched_seconds, 0);
        assert_eq!(mar03.intensity_level, 0);

        let after_gap = NaiveDate::from_ymd_opt(2024, 3, 7).unwrap();
        let gapped = get_study_heatmap_in_db(&db, 2024, after_gap).unwrap();
        assert_eq!(gapped.current_streak_days, 0);

        let non_leap =
            get_study_heatmap_in_db(&db, 2025, NaiveDate::from_ymd_opt(2025, 1, 2).unwrap())
                .unwrap();
        assert_eq!(non_leap.days.len(), 365);
        assert_eq!(non_leap.total_watched_seconds, 9999);
        assert_eq!(non_leap.current_streak_days, 1);
    }

    #[test]
    fn record_pomodoro_completed_upserts_and_preserves_watched_seconds() {
        let db = Database::open_in_memory().unwrap();

        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
                 VALUES ('2026-04-10', 42, 1500, 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let first = record_pomodoro_completed_in_db(&db, 42, "2026-04-10").unwrap();
        let second = record_pomodoro_completed_in_db(&db, 42, "2026-04-10").unwrap();
        let general = record_pomodoro_completed_in_db(&db, 0, "2026-04-10").unwrap();

        assert_eq!(first, 1);
        assert_eq!(second, 2);
        assert_eq!(general, 1);

        let watched_after: i64 = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT watched_seconds FROM study_sessions WHERE day_iso = '2026-04-10' AND course_id = 42",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(watched_after, 1500);

        assert!(matches!(
            record_pomodoro_completed_in_db(&db, -1, "2026-04-10"),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn export_portfolio_markdown_aggregates_courses_and_writes_file() {
        let db = Database::open_in_memory().unwrap();
        seed_account(&db, "acc-1");

        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO courses (id, account_id, title, instructor_name, total_duration_sec, completion_ratio)
                 VALUES
                    (101, 'acc-1', 'Rust Systems Programming', 'Elena Vance', 36000, 1.0),
                    (102, 'acc-1', 'Distributed Consensus', 'Marcus Chen', 18000, 0.5),
                    (103, 'acc-1', 'Unstarted Course', 'No Activity', 7200, 0.0)",
                [],
            )?;
            conn.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES
                    (1, 101, 'acc-1', 1, 'Ownership'),
                    (2, 102, 'acc-1', 1, 'Raft')",
                [],
            )?;
            conn.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec, is_completed)
                 VALUES
                    (1001, 1, 101, 'acc-1', 1, 'Lifetimes', 'Video', 1800, 1),
                    (1002, 1, 101, 'acc-1', 2, 'Async Pinning', 'Video', 2400, 1),
                    (1003, 2, 102, 'acc-1', 1, 'Leader Election', 'Video', 1500, 1),
                    (1004, 2, 102, 'acc-1', 2, 'Log Replication', 'Video', 1500, 0)",
                [],
            )?;
            conn.execute(
                "INSERT INTO study_sessions (day_iso, course_id, watched_seconds, pomodoros_completed)
                 VALUES
                    ('2026-05-01', 101, 3661, 2),
                    ('2026-05-02', 101, 1800, 1),
                    ('2026-05-02', 102, 900, 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO notes (id, course_id, lecture_id, position_sec, transcript_anchor_text, note_type, markdown_body, updated_at)
                 VALUES
                    ('n1', 101, 1001, 120, 'Borrow checker enforces aliasing XOR mutability', 'highlight', 'Aliasing XOR mutability eliminates data races at compile time', 1000),
                    ('n2', 101, 1002, 300, NULL, 'note', '# Pinning\nSelf-referential futures require Pin', 1001)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let dir = temp_dir("portfolio");
        let generated_on = NaiveDate::from_ymd_opt(2026, 5, 10).unwrap();

        let export = export_portfolio_markdown_in_db(&db, &dir, &[], generated_on).unwrap();
        assert_eq!(export.courses_included, 2);
        assert_eq!(export.total_watched_seconds, 6361);
        assert_eq!(export.total_completed_lectures, 3);
        assert!(export.markdown.contains("# Technical Learning Portfolio"));
        assert!(export.markdown.contains("Rust Systems Programming"));
        assert!(export.markdown.contains("Elena Vance"));
        assert!(export.markdown.contains("100% (2 / 2 lectures)"));
        assert!(export.markdown.contains("Distributed Consensus"));
        assert!(export.markdown.contains("50% (1 / 2 lectures)"));
        assert!(export.markdown.contains("01:46:01"));
        assert!(export
            .markdown
            .contains("Aliasing XOR mutability eliminates data races at compile time"));
        assert!(!export.markdown.contains("Unstarted Course"));

        let saved_path = export.saved_path.expect("saved_path should be populated");
        let on_disk = std::fs::read_to_string(&saved_path).unwrap();
        assert_eq!(on_disk, export.markdown);

        let filtered = export_portfolio_markdown_in_db(&db, &dir, &[102], generated_on).unwrap();
        assert_eq!(filtered.courses_included, 1);
        assert_eq!(filtered.total_watched_seconds, 900);
        assert_eq!(filtered.total_completed_lectures, 1);
        assert!(filtered.markdown.contains("Distributed Consensus"));
        assert!(!filtered.markdown.contains("Rust Systems Programming"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
