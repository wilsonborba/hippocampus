CREATE TABLE IF NOT EXISTS external_file_cleanup (
    id TEXT PRIMARY KEY,
    source_system TEXT NOT NULL,
    external_id TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS ix_external_file_cleanup_due
    ON external_file_cleanup (next_attempt_at, created_at);
