-- Shared sign-in failure window. PostgreSQL, rather than process memory,
-- keeps the account throttle consistent across restarts and replicas. The
-- application deliberately does not trust client-supplied forwarding headers;
-- configure an IP/WAF limit at the known reverse proxy separately.
CREATE TABLE login_failure (
    email TEXT PRIMARY KEY CHECK (char_length(email) BETWEEN 1 AND 320),
    window_started TIMESTAMPTZ NOT NULL,
    failures SMALLINT NOT NULL CHECK (failures > 0),
    updated_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX login_failure_updated_at_idx ON login_failure (updated_at);
