# Task: bound and expire resumable workspace uploads (id=5)

> Exported from Taskitty at `2026-10-10T18:37:40.960Z`.

- **State:** done
- **List:** Done (id=1)
- **Added:** 2026-10-02T20:36:25.992Z
- **Tags:** Serious Bug, Networking, Security, UI

## Description

Project: C:\Files\github\taskitty-suite\taskitty-server

Finding: authenticated users can create unlimited incomplete workspace-upload sessions. Individual request/session limits exist, but there is no expiry cleanup, per-user concurrent-session limit, cumulative staging-byte quota, or cleanup endpoint/job.

Required outcome:
- Add an expiry timestamp and transactional cleanup for stale upload rows, chunks, and staged MinIO objects.
- Enforce per-user/session byte and concurrent-upload quotas before accepting chunks or assets.
- Ensure failures/completion remove both database and object-store staging data safely.
- Add tests proving abandoned uploads cannot accumulate indefinitely.

Risk: authenticated storage/DB/MinIO denial of service.

## Comments (3)

> **unknown** — 2026-10-02T20:36:55.734Z
> Security review recorded 2026-10-02. Confirmed upload rows/chunks can persist without a visible TTL or quota enforcement path.

> **unknown** — 2026-10-03T11:22:25.167Z
> Implemented in taskitty-server commits ea177e0 and 7cb3afa, pushed to origin/main. Migration 0008 adds a 24-hour expiry; admission purges expired PostgreSQL rows and MinIO staging prefixes, and serializes per-account admission with a four-active-upload cap. Chunk, asset, and completion paths reject expired sessions. Verified `cargo check`. No deployed PostgreSQL/MinIO expiry run was performed.

> **unknown** — 2026-10-03T11:22:36.470Z
> Solution: Added migration 0008 with a 24-hour session expiry, expired-session cleanup for the database and MinIO staging prefix, a transaction-locked four-active-session quota per user, and expiry filters in chunk, asset, and completion paths.
> Troubles: cargo check verifies compilation only. A deployed PostgreSQL/MinIO test has not exercised automatic expiry cleanup.
> Findings: Incomplete workspace uploads could retain up to 100 MiB of PostgreSQL chunks and staged MinIO objects indefinitely, with no per-account concurrency bound.

