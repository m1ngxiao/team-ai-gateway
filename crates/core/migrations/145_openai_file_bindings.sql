CREATE TABLE IF NOT EXISTS openai_file_bindings (
    file_id TEXT PRIMARY KEY,
    platform_key_hash TEXT NOT NULL,
    account_id TEXT NOT NULL,
    file_name TEXT,
    mime_type TEXT,
    purpose TEXT,
    byte_size INTEGER,
    status TEXT NOT NULL DEFAULT 'uploaded',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_openai_file_bindings_account_id
    ON openai_file_bindings(account_id, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_openai_file_bindings_key_hash
    ON openai_file_bindings(platform_key_hash, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_openai_file_bindings_last_used_at
    ON openai_file_bindings(last_used_at DESC);
