-- Resumable uploads are bounded server-side: an abandoned session must not
-- retain its PostgreSQL chunks or private MinIO staging prefix indefinitely.
ALTER TABLE shared_workspace_upload
    ADD COLUMN expires_at TIMESTAMPTZ NOT NULL DEFAULT (now() + INTERVAL '24 hours');

CREATE INDEX shared_workspace_upload_expiry_idx
    ON shared_workspace_upload (expires_at);
