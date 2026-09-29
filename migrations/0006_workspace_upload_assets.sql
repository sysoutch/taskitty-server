-- Attachment objects for a first-time workspace are staged under an upload
-- UUID. Completion promotes only the hashes referenced by the submitted
-- snapshot into the new workspace manifest and filesystem directory.
CREATE TABLE shared_workspace_upload_asset (
    upload_id UUID NOT NULL REFERENCES shared_workspace_upload(id) ON DELETE CASCADE,
    sha256 CHAR(64) NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    byte_len BIGINT NOT NULL CHECK (byte_len > 0 AND byte_len <= 52428800),
    PRIMARY KEY (upload_id, sha256)
);
