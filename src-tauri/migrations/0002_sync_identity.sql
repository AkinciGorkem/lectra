ALTER TABLE courses ADD COLUMN is_listed INTEGER NOT NULL DEFAULT 1;
ALTER TABLE sections ADD COLUMN is_listed INTEGER NOT NULL DEFAULT 1;
ALTER TABLE lectures ADD COLUMN is_listed INTEGER NOT NULL DEFAULT 1;

ALTER TABLE sections ADD COLUMN remote_id INTEGER;
ALTER TABLE lectures ADD COLUMN remote_id INTEGER;
ALTER TABLE lectures ADD COLUMN remote_class TEXT;

UPDATE sections SET remote_id = id WHERE id != 0;
UPDATE sections
SET remote_id = 0
WHERE id IN (
    SELECT MAX(id)
    FROM sections
    WHERE id < 0 AND title = 'General'
    GROUP BY account_id, course_id
);

UPDATE lectures
SET remote_id = CASE WHEN id > 0 THEN id END,
    remote_class = CASE asset_type
        WHEN 'Video' THEN 'lecture'
        WHEN 'Article' THEN 'lecture'
        WHEN 'Quiz' THEN 'quiz'
    END;

CREATE UNIQUE INDEX idx_sections_remote_identity
    ON sections(account_id, course_id, remote_id);
CREATE UNIQUE INDEX idx_lectures_remote_identity
    ON lectures(account_id, course_id, remote_id, remote_class);
