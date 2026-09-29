-- Online Taskitty workspaces retain their exact SQLite bytes so desktop and
-- Unity-compatible local caches share one format. `revision` is the optimistic
-- concurrency fence: a client may replace a snapshot only at the revision it
-- originally downloaded.
CREATE TABLE shared_workspace (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    snapshot BYTEA NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE shared_workspace_member (
    workspace_id UUID NOT NULL REFERENCES shared_workspace(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('owner', 'editor', 'viewer')),
    PRIMARY KEY (workspace_id, user_id)
);

CREATE INDEX shared_workspace_member_user_idx ON shared_workspace_member (user_id, workspace_id);
