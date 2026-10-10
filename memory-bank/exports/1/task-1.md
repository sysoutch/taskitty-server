# Task: Check if the server already implements proper rate limit system and all the clients (frontend, taskitty rust, android) handle calls properly for large amount of things that were done at once and if it still hits a rate limit once it should properly react to it (id=1)

> Exported from Taskitty at `2026-10-10T18:37:40.960Z`.

- **State:** doing
- **List:** Doing (id=3)
- **Added:** 2026-09-29T23:32:52.944Z

## Description

_No description._

## Comments (2)

> **unknown** — 2026-10-03T15:32:46.040Z
> Audit/progress: server already had 429 admission only for failed-login throttling and active workspace-upload caps, but omitted Retry-After; browser, Rust desktop, and Android collapsed it into generic errors. Added a standard 60-second Retry-After response and client-safe backpressure messages (no mutation auto-retry, so queued writes are not duplicated). Focused server test, web TypeScript check, Rust cargo check, and Android JBR Kotlin compile pass. Task remains Doing: broader per-route server/edge limits require deliberate route budgets and trusted Traefik/WAF configuration.

> **unknown** — 2026-10-04T15:36:20.533Z
> Progress in local commit 776ac25 (not pushed): added a dedicated Traefik auth router for /v1/auth/login and /v1/auth/register with a per-remote-address token bucket (10/minute, burst 20), retaining the durable per-account throttle. No X-Forwarded-For source override. Browser API now recognizes plain-text proxy 429 before JSON parsing and falls back to a 60-second delay when Retry-After is absent; regression tests cover proxy/app 429s. Docker Compose config, web TypeScript check, and web production build passed. Not deployed: live Traefik router identity, separate-client behavior, spoofed-header resistance, and NAT/CDN effects remain to verify.

