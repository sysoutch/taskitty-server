-- Bearer-token generation per account. Password reset increments this value so
-- all prior JWTs fail the server-side session check immediately.
ALTER TABLE app_user ADD COLUMN session_version BIGINT NOT NULL DEFAULT 0 CHECK (session_version >= 0);
