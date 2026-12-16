ALTER TABLE sync_roots ADD COLUMN last_error_code TEXT;
ALTER TABLE sync_roots ADD COLUMN last_error_message TEXT;
ALTER TABLE sync_roots ADD COLUMN last_error_at INTEGER;
