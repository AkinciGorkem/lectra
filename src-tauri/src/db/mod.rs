use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

struct Migration {
    version: i64,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("../../migrations/0001_initial_schema.sql"),
    },
    Migration {
        version: 2,
        sql: include_str!("../../migrations/0002_sync_identity.sql"),
    },
    Migration {
        version: 3,
        sql: include_str!("../../migrations/0003_course_slug.sql"),
    },
    Migration {
        version: 4,
        sql: include_str!("../../migrations/0004_course_path.sql"),
    },
];

const PRAGMAS_SQL: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 5000;
";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FtsSearchHit {
    pub source_type: String,
    pub course_id: i64,
    pub lecture_id: i64,
    pub timestamp_ms: i64,
    pub snippet: String,
    pub bm25_score: f64,
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database").finish_non_exhaustive()
    }
}

impl Database {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        Self::initialize(Connection::open(path)?)
    }

    pub fn open_in_memory() -> AppResult<Self> {
        Self::initialize(Connection::open_in_memory()?)
    }

    fn initialize(mut conn: Connection) -> AppResult<Self> {
        conn.execute_batch(PRAGMAS_SQL)?;
        run_migrations(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> AppResult<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|err| AppError::Database(format!("database lock poisoned: {err}")))
    }

    pub fn with_conn<T, F>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&Connection) -> AppResult<T>,
    {
        let guard = self.lock_conn()?;
        f(&guard)
    }

    pub fn with_tx<T, F>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&Transaction<'_>) -> AppResult<T>,
    {
        let mut guard = self.lock_conn()?;
        let tx = guard.transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn index_fts_entry(
        &self,
        source_type: &str,
        course_id: i64,
        lecture_id: i64,
        timestamp_ms: i64,
        content: &str,
    ) -> AppResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![source_type, course_id, lecture_id, timestamp_ms, content],
            )?;
            Ok(())
        })
    }

    pub fn delete_fts_for_lecture(&self, lecture_id: i64) -> AppResult<usize> {
        self.with_conn(|conn| {
            Ok(conn.execute(
                "DELETE FROM library_search_fts WHERE lecture_id = ?1",
                params![lecture_id],
            )?)
        })
    }

    pub fn delete_fts_for_note(&self, lecture_id: i64, timestamp_ms: i64) -> AppResult<usize> {
        self.with_conn(|conn| {
            Ok(conn.execute(
                "DELETE FROM library_search_fts
                 WHERE lecture_id = ?1
                   AND timestamp_ms = ?2
                   AND source_type IN ('note', 'highlight', 'ocr_code')",
                params![lecture_id, timestamp_ms],
            )?)
        })
    }

    pub fn search_fts(&self, query: &str, limit: usize) -> AppResult<Vec<FtsSearchHit>> {
        let sanitized = sanitize_fts5_query(query);
        if sanitized.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT source_type,
                        course_id,
                        lecture_id,
                        timestamp_ms,
                        snippet(library_search_fts, 4, '<mark>', '</mark>', '...', 16),
                        bm25(library_search_fts)
                 FROM library_search_fts
                 WHERE content MATCH ?1
                 ORDER BY bm25(library_search_fts) ASC
                 LIMIT ?2",
            )?;

            let rows = stmt.query_map(params![sanitized, limit_i64], |row| {
                Ok(FtsSearchHit {
                    source_type: row.get(0)?,
                    course_id: row.get(1)?,
                    lecture_id: row.get(2)?,
                    timestamp_ms: row.get(3)?,
                    snippet: row.get(4)?,
                    bm25_score: row.get(5)?,
                })
            })?;

            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

fn run_migrations(conn: &mut Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    for migration in MIGRATIONS {
        let tx = conn.transaction()?;
        let already_applied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
            params![migration.version],
            |row| row.get(0),
        )?;

        if !already_applied {
            tx.execute_batch(migration.sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![migration.version, Utc::now().timestamp()],
            )?;
        }
        tx.commit()?;
    }

    Ok(())
}

/// Tokenizes arbitrary user input into quoted FTS5 prefix terms so control characters
/// and boolean keywords cannot trigger FTS5 syntax errors.
pub fn sanitize_fts5_query(raw: &str) -> String {
    raw.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| format!("\"{token}\"*"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests;
