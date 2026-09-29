-- Attachment bytes are stored in the app's persistent filesystem volume, not
-- in PostgreSQL. This table is the authenticated workspace-scoped manifest;
-- the path itself is derived only from workspace UUID + validated SHA-256.
CREATE TABLE shared_workspace_asset (
    workspace_id UUID NOT NULL REFERENCES shared_workspace(id) ON DELETE CASCADE,
    sha256 CHAR(64) NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    byte_len BIGINT NOT NULL CHECK (byte_len > 0 AND byte_len <= 52428800),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, sha256)
);
CREATE INDEX shared_workspace_asset_workspace_idx
    ON shared_workspace_asset (workspace_id, created_at);
