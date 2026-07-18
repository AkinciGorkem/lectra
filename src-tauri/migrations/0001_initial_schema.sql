CREATE TABLE accounts (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    account_type TEXT NOT NULL CHECK (account_type IN ('personal', 'personal_plan', 'business', 'gale')),
    portal_subdomain TEXT NOT NULL,
    keyring_service_key TEXT NOT NULL,
    last_sync_at INTEGER
);

CREATE TABLE courses (
    id INTEGER NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    instructor_name TEXT,
    thumbnail_url TEXT,
    total_duration_sec INTEGER NOT NULL DEFAULT 0,
    avg_rating REAL NOT NULL DEFAULT 0.0,
    completion_ratio REAL NOT NULL DEFAULT 0.0,
    is_drm_flagged INTEGER NOT NULL DEFAULT 0,
    local_vault_encrypted INTEGER NOT NULL DEFAULT 0,
    local_storage_path TEXT,
    roadmap_order INTEGER,
    last_accessed_at INTEGER,
    PRIMARY KEY (id, account_id)
);

CREATE TABLE sections (
    id INTEGER PRIMARY KEY,
    course_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    object_index INTEGER NOT NULL,
    title TEXT NOT NULL,
    is_pruned INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (course_id, account_id) REFERENCES courses(id, account_id) ON DELETE CASCADE
);

CREATE TABLE lectures (
    id INTEGER PRIMARY KEY,
    section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE,
    course_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    object_index INTEGER NOT NULL,
    title TEXT NOT NULL,
    asset_type TEXT NOT NULL CHECK (asset_type IN ('Video', 'Article', 'Quiz', 'CodingExercise')),
    duration_sec INTEGER NOT NULL DEFAULT 0,
    last_position_sec INTEGER NOT NULL DEFAULT 0,
    is_completed INTEGER NOT NULL DEFAULT 0,
    is_drm_protected INTEGER NOT NULL DEFAULT 0,
    offline_status TEXT NOT NULL DEFAULT 'none' CHECK (offline_status IN ('none', 'queued', 'downloading', 'complete', 'missing_files', 'error')),
    local_video_path TEXT,
    video_codec TEXT,
    stream_url_cache TEXT,
    attachments_json TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE subtitle_cues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lecture_id INTEGER NOT NULL REFERENCES lectures(id) ON DELETE CASCADE,
    lang TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    raw_text TEXT NOT NULL,
    repaired_text TEXT NOT NULL,
    embedding_blob BLOB
);

CREATE INDEX idx_subtitle_cues_lecture_lang ON subtitle_cues(lecture_id, lang, start_ms);

CREATE VIRTUAL TABLE library_search_fts USING fts5(
    source_type,
    course_id UNINDEXED,
    lecture_id UNINDEXED,
    timestamp_ms UNINDEXED,
    content,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE notes (
    id TEXT PRIMARY KEY,
    course_id INTEGER NOT NULL,
    lecture_id INTEGER NOT NULL REFERENCES lectures(id) ON DELETE CASCADE,
    position_sec INTEGER NOT NULL,
    transcript_anchor_text TEXT,
    note_type TEXT NOT NULL DEFAULT 'note' CHECK (note_type IN ('note', 'highlight', 'ocr_code')),
    markdown_body TEXT NOT NULL,
    screenshot_path TEXT,
    obsidian_rel_path TEXT,
    obsidian_file_hash TEXT,
    updated_at INTEGER NOT NULL
);

CREATE TABLE download_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lecture_id INTEGER NOT NULL UNIQUE REFERENCES lectures(id) ON DELETE CASCADE,
    target_resolution INTEGER NOT NULL DEFAULT 1080,
    include_subtitles INTEGER NOT NULL DEFAULT 1,
    include_attachments INTEGER NOT NULL DEFAULT 1,
    compress_hevc INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    bytes_downloaded INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN ('pending', 'scheduled_night', 'active', 'paused', 'completed', 'failed')),
    retry_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT
);

CREATE TABLE study_sessions (
    day_iso TEXT NOT NULL,
    course_id INTEGER NOT NULL,
    watched_seconds INTEGER NOT NULL DEFAULT 0,
    pomodoros_completed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day_iso, course_id)
);
