# Task: make login abuse controls bounded and deployment-safe (id=6)

> Exported from Taskitty at `2026-10-10T18:37:40.960Z`.

- **State:** doing
- **List:** Doing (id=3)
- **Added:** 2026-10-02T20:36:27.402Z
- **Tags:** Bug, Security, UI, Documentation

## Description

Project: C:\Files\github\taskitty-suite\taskitty-server

Finding: failed-login tracking is an unbounded process-local HashMap keyed only by email. Attackers can bypass it with distinct emails, consume memory with arbitrary addresses, and clear it by restarting/scaling the service.

Required outcome:
- Add a bounded, proxy-aware rate limit at Caddy/reverse-proxy level for auth endpoints.
- Use bounded account and source-IP controls; do not trust forwarded-IP headers unless the proxy is trusted.
- Keep generic authentication errors and add tests/operational documentation.

Risk: credential-stuffing/brute-force resistance is weaker than intended and login attempts can cause memory pressure.

## Comments (6)

> **unknown** — 2026-10-02T20:36:57.174Z
> Security review recorded 2026-10-02. Confirmed auth throttling is an in-memory unbounded map keyed only by email.

> **unknown** — 2026-10-03T11:23:59.767Z
> Progress: added a 4,096-identity cap with oldest-entry eviction to the in-process failed-login tracker; `cargo check` passes. This closes unbounded local memory growth from distinct emails. It is intentionally not marked done: per-email throttling remains bypassable across identities and a deployment-safe per-client limiter must not trust forwarded IP headers until Traefik trusted-proxy behavior is explicitly designed and verified.

> **unknown** — 2026-10-03T11:35:07.156Z
> Progress: replaced the process-local failure HashMap with PostgreSQL migration 0009 and atomic per-account failure-window updates. The limit now survives restarts and is shared by replicas; unknown-email attempts do not create unbounded rows. `cargo check` passes. This remains Doing: a real per-client/IP edge limit must be configured at Traefik/WAF, because application code must not blindly trust X-Forwarded-For.

> **unknown** — 2026-10-03T15:34:09.172Z
> Further audit finding: password reset updates only password_hash while already-issued JWTs remain valid for their full 12-hour expiry. A complete account-security follow-up needs a persistent session-version or not-before value checked for every bearer request, so password reset can revoke existing tokens. This has been identified but not implemented in this commit series.

> **unknown** — 2026-10-03T15:35:40.810Z
> Security follow-up implemented: migration 0010 adds app_user.session_version; each issued JWT carries it, middleware compares it to PostgreSQL on every bearer request, and reset-password increments it. Password resets now revoke old tokens immediately across replicas; pre-change JWTs fail closed because they lack the required claim. `cargo check` and focused session-version JWT test pass. Live migration/deployment and authenticated-request verification remain outstanding.

> **unknown** — 2026-10-04T15:36:18.194Z
> Progress in local commit 776ac25 (not pushed): added a dedicated Traefik auth router for /v1/auth/login and /v1/auth/register with a per-remote-address token bucket (10/minute, burst 20), retaining the durable per-account throttle. No X-Forwarded-For source override. Browser API now recognizes plain-text proxy 429 before JSON parsing and falls back to a 60-second delay when Retry-After is absent; regression tests cover proxy/app 429s. Docker Compose config, web TypeScript check, and web production build passed. Not deployed: live Traefik router identity, separate-client behavior, spoofed-header resistance, and NAT/CDN effects remain to verify.

