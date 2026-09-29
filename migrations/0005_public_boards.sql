CREATE TABLE shared_public_board (
    public_id UUID PRIMARY KEY,
    workspace_id UUID NOT NULL REFERENCES shared_workspace(id) ON DELETE CASCADE,
    board_id BIGINT NOT NULL,
    public_label TEXT NOT NULL DEFAULT '' CHECK (char_length(public_label) <= 120),
    hidden_list_ids JSONB NOT NULL DEFAULT '[]'::jsonb,
    show_descriptions BOOLEAN NOT NULL DEFAULT TRUE,
    show_tags BOOLEAN NOT NULL DEFAULT TRUE,
    show_images BOOLEAN NOT NULL DEFAULT FALSE,
    show_due_dates BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (workspace_id, board_id)
);
CREATE INDEX shared_public_board_workspace_idx ON shared_public_board(workspace_id);
