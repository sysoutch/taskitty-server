# Attachment object-store plan

> **Status (2026-09):** The durable backend moved from the service volume to a
> private MinIO/S3 bucket (`src/storage.rs`). Browsers upload and download
> through short-lived presigned URLs; the legacy filesystem volume remains as a
> read fallback with on-demand promotion, plus one-shot `migrate-assets-to-minio`
> and `reconcile-assets` maintenance commands. The content-addressed layout,
> digest verification, and manifest rules below are unchanged.

## Decision

New attachment bytes move out of SQLite and PostgreSQL into a persistent,
content-addressed filesystem object store. SQLite retains attachment metadata
and a managed object key; PostgreSQL retains workspace/revision metadata and a
manifest of uploaded objects. Existing embedded attachment BLOBs are retained
until an explicit, recoverable migration has completed.

This is intentionally a shared protocol, not a server-only setting. A desktop
or Android client that receives a SQLite attachment row must be able to fetch
the matching object before rendering it.

## Storage layout

- Object identity is the lowercase SHA-256 of its bytes.
- Server path: `${TASKITTY_ASSET_ROOT}/{workspace UUID}/{sha256}`. The Docker
  `taskitty-asset-data` volume survives container replacement.
- Desktop path: a workspace-scoped asset directory under Taskitty data, with
  the same hash filenames. It is never a user-selected arbitrary path.
- SQLite `attachment.file` is `NULL` for migrated/created managed objects;
  `filePath` contains a clearly namespaced managed key, not an absolute path.
- Keep legacy absolute paths, links, and BLOB rows readable. They are not
  silently rewritten.

## Sync protocol

1. A client hashes local attachment bytes and writes them atomically into its
   asset cache.
2. Before a snapshot commit, it asks the server manifest which hashes are
   missing and uploads only those objects. Uploads verify SHA-256 and have a
   per-object size ceiling.
3. It commits the SQLite snapshot with the expected workspace revision. The
   service validates every managed object key referenced by that snapshot and
   atomically advances the revision/manifest.
4. A pulling client installs the SQLite snapshot without attachment bytes.
   It shows managed attachment metadata and downloads an object only after the
   user explicitly chooses to open or download that attachment; the client then
   verifies its digest and stores it in the local cache. Pull must never fetch
   all attachment objects automatically.
5. Failed or stale snapshot commits leave objects harmlessly unreferenced.
   Garbage collection runs only after a grace period and only for objects not
   referenced by any retained workspace revision.

## Migration and recovery

- Add a desktop Settings action: **Migrate attachments to filesystem**. It
  creates a database backup, copies BLOB bytes to hash-addressed files using
  temp-file + rename, updates SQLite rows in one transaction, and verifies
  every digest before clearing each BLOB.
- Do not migrate automatically on first open. Users may have backup tools or
  older Taskitty/Unity clients that expect embedded BLOBs.
- Offer a reverse **portable export** that packages the SQLite file and its
  managed asset directory together. Import verifies hashes before registering
  the workspace.
- Deleting an attachment first removes SQLite links; local/server object
  cleanup is deferred and reference-counted/grace-period based.

## Rollout order

1. Server persistent object volume, authenticated object upload/download, and
   manifest schema (this starting change).
2. Desktop asset-store helper plus read compatibility for legacy BLOBs.
3. Desktop explicit migration and asset-aware shared push/pull.
4. Android object cache and manifest-aware pull before treating filesystem
   attachments as supported for shared workspaces.
5. Browser attachment upload/detail UI using the same endpoints.
6. Enable validation of managed object keys during snapshot commits and then
   add conservative garbage collection/observability.

## Implementation status (2026-09-29)

- Server object volume, manifest migration, authenticated SHA-256 upload/list/
  download routes, atomic writes, integrity reads, and snapshot-manifest
  validation for existing shared workspaces are implemented. A push that names
  a managed key now fails before its revision advances if the object has not
  reached that workspace manifest.
- Desktop has the managed-key helper, legacy-BLOB-compatible card attachment
  reads, and an explicit backup-producing migration action in Settings. The
  action is intentionally available only for a registered local source
  workspace. An online cache is not a safe migration target yet: a subsequent
  push would create snapshot references to sidecar objects the service has not
  received. For the current single-user testing model, migrate the local source
  first. Desktop push now uploads only missing verified sidecar hashes before
  committing an *existing* online cache snapshot. First-time conversion now
  stages each local managed object under the private upload ID, verifies every
  snapshot key at completion, and promotes the objects plus manifest with the
  new workspace. Direct JSON creation refuses managed attachment keys so it
  cannot bypass the staged path.
- A migrated desktop workspace records its filesystem-storage decision. New
  card and comment attachments then write verified sidecar objects instead of
  regressing to SQLite BLOBs; legacy workspaces retain legacy BLOB behavior.
- Not implemented: user-initiated object download/open actions, Android cache
  support, browser uploads, and garbage collection.

## Implementation status (2026-09-30)

- The hosted web client (`web/`) now implements rollout step 5 for the browser:
  the Backstage task editor lists a task's managed attachments with sizes,
  downloads them through short-lived presigned GET URLs, and removes links with
  the same revision guard as every shared edit. Uploads hash each file locally
  (SHA-256), exchange the digest for a presigned PUT, stream bytes straight to
  object storage with progress reporting, then confirm so the server re-hashes
  before the manifest accepts it. Digests already in the workspace manifest are
  linked without re-uploading; viewers get read-only lists.
- Not implemented: Android cache support and garbage collection.

## Security and operations

- Access to every object requires membership in that workspace; object hashes
  are not public URLs.
- Hashes provide integrity/deduplication, not confidentiality. TLS protects
  transit; disk encryption or encrypted volumes protect server-at-rest data.
- Enforce a maximum object size, canonical 64-character hex hashes, atomic
  writes, and no path derived from a user-provided filename.
- Back up the PostgreSQL volume and `taskitty-asset-data` together. Losing
  either makes a shared workspace incomplete.
