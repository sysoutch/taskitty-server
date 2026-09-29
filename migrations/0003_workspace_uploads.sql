-- Resumable binary staging for large SQLite workspace snapshots. A staging
-- upload is never visible as a workspace until its completion transaction has
-- verified every byte and installed the complete snapshot.
CREATE TABLE shared_workspace_upload (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
    workspace_id UUID REFERENCES shared_workspace(id) ON DELETE CASCADE,
    workspace_name TEXT,
    expected_revision BIGINT,
    total_bytes BIGINT NOT NULL CHECK (total_bytes > 0 AND total_bytes <= 104857600),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((workspace_id IS NULL AND workspace_name IS NOT NULL AND expected_revision IS NULL)
        OR (workspace_id IS NOT NULL AND workspace_name IS NULL AND expected_revision > 0))
);

CREATE TABLE shared_workspace_upload_chunk (
    upload_id UUID NOT NULL REFERENCES shared_workspace_upload(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
    payload BYTEA NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 1048576),
    PRIMARY KEY (upload_id, chunk_index)
);

CREATE INDEX shared_workspace_upload_user_idx ON shared_workspace_upload (user_id, created_at);
