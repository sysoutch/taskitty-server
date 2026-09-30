-- Managed attachments keep their original filename so presigned downloads can
-- restore it in Content-Disposition. Nullable: rows created before this column
-- (and desktop uploads, which never send a name) stay NULL and fall back to
-- the digest as the suggested download name.
ALTER TABLE shared_workspace_asset ADD COLUMN name TEXT CHECK (char_length(name) <= 255);
ALTER TABLE shared_workspace_upload_asset ADD COLUMN name TEXT CHECK (char_length(name) <= 255);
