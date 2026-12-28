# Taskitty Server

> **Status: alpha.** Back up your database and object storage before upgrading.
> See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

![The public welcome page of a Taskitty server](docs/images/welcome.png)

| Clients | Backstage sign-in |
| --- | --- |
| ![The welcome page section that links the desktop app, the Android app and the server](docs/images/clients.png) | ![The Backstage sign-in page for workspace owners](docs/images/backstage-sign-in.png) |

The pictures show the public pages of a running server. Accounts are created
only by the server's administrator.

Taskitty Server is the self-hosted shared-workspace API and browser frontend.
The Rust package and container binary still use the internal
`global-data-service` name for deployment compatibility.

This is a standalone, self-hosted multi-user service for a Debian server. It
publishes a small website and a versioned JSON API over HTTPS, with PostgreSQL
as the durable database. Matrix is intentionally not part of this first
version.

## How this relates to Taskitty Rust desktop

Taskitty has two products to release. The **Taskitty Rust desktop app** is
installed on each user's computer; many users can run their own copy, and
local workspaces do not require a server. **Global Data Service + its web
frontend** is deployed by a user/team to their Debian server. Each person can
choose to use the desktop app, Android app, or hosted frontend to access an
online workspace, and can switch between clients; multiple people and client
types can collaborate through that same service according to account
permissions. The desktop app itself is not hosted on Debian: it contacts the
service over HTTPS for online-workspace operations and remains usable
locally/offline. The products' source repositories, build pipelines, and
release artifacts remain independent.

It provides:

- user registration and login with Argon2id password hashing;
- durable per-account login-failure throttling shared by restarts and replicas;
- standard `429` responses with `Retry-After` so browser, desktop, and Android
  clients can preserve queued writes and tell users when to retry;
- 12-hour signed bearer tokens;
- password resets revoke existing bearer tokens through a persisted session
  version check on every authenticated request;
- owner-isolated JSON documents (`collection` + `data`), suitable as a neutral
  foundation until the actual application domain is defined;
- PostgreSQL migrations and persistent database storage;
- Traefik-managed TLS through the server's existing public reverse proxy.
  PostgreSQL remains on this service's private Docker network.
- online Taskitty workspaces: versioned SQLite snapshots with owner/editor/viewer
  memberships and conflict-safe conditional uploads.
- a same-origin browser console at `/` for account sign-in, shared-workspace
  board browsing and task editing, plus owner-controlled member access
  management.

## Deploy on Debian

1. Provision Docker Engine plus the Compose plugin on the Debian host:

   ```powershell
   .\taskitty-server\scripts\provision-debian-docker.ps1 -SshUser root
   ```

   A non-root user is added to the `docker` group; log out and reconnect before
   deploying. Point a public DNS `A`/`AAAA`
   record at the server. The existing Traefik proxy owns ports 80/443 and
   obtains and renews the certificate automatically.

   For the intended hostname, replace the current `taskitty.urage.net` DNS
   target with an `A` record for `95.179.186.236` (and remove its existing
   CNAME). Also point an `A`/`AAAA` record for `s3.taskitty.urage.net` at
   the same server: presigned attachment upload/download URLs are served from
   that host, and Traefik needs it to resolve before issuing its certificate.
   Wait for both names to resolve publicly before the first deployment;
   otherwise Traefik's ACME certificate request will fail.
2. Run the PowerShell deployment script from this repository. It defaults to
   `95.179.186.236`, copies only this service into
   `~/taskitty-global-data-service`, generates a server-side `.env` on the
   first run, and preserves it on later deployments:

   ```powershell
   .\taskitty-server\scripts\deploy-debian.ps1
   # If the server uses a non-root SSH account or a particular key:
   .\taskitty-server\scripts\deploy-debian.ps1 -SshUser deploy -IdentityFile ~/.ssh/id_ed25519
   ```

   The script requires a DNS name because trusted HTTPS certificates cannot be
   issued for an IP address. It only connects when run (use `-WhatIf` to verify
   packaging without SSH), asks for the SSH user when `-SshUser` is omitted
   (press Enter to use `root`), and never prints or copies the production secrets.
   If your local PowerShell execution policy blocks scripts, use the one-off
   invocation `powershell -ExecutionPolicy Bypass -File
   .\taskitty-server\scripts\deploy-debian.ps1`.

3. Check
   `curl https://taskitty.urage.net/health`.

   For a build that supports Android shared-board browsing, this unauthenticated
   probe should return `401` (the route exists but requires a bearer token), not
   `404`:

   ```powershell
   curl.exe -sS -o NUL -w "%{http_code}" https://taskitty.urage.net/v1/shared-workspaces/00000000-0000-0000-0000-000000000000/boards
   ```

The health endpoint confirms the API is responding, but it does not test object
storage. For the incident findings and S3 checks, see
[Debian deployment findings](docs/debian-minio-findings.md). A longer setup
walkthrough is available as a [blog draft](blog/deploying-taskitty-server-on-debian.md).

The Compose file attaches only the `app` container to the existing external
Docker network named `traefik`. Its labels use the host's known `web-secure`
entrypoint and `default` certificate resolver. Matrix containers, databases,
and application networks are not attached to this service.

The application deliberately does not derive client IP addresses from
`X-Forwarded-For`: accepting that header without a hardened trusted-proxy
boundary would let callers choose their own rate-limit identity. The Compose
labels route `/v1/auth/login` and `/v1/auth/register` through a dedicated
Traefik token-bucket middleware (10 requests/minute, burst 20) before the app.
It uses Traefik's default remote-address identity, **not** a caller-controlled
header; the app's durable per-account failed-login throttle remains a second
layer. On this single-Traefik deployment, the edge bucket is process-local and
resets when Traefik restarts. It does not by itself protect multiple Traefik
replicas, nor does it limit non-auth routes. Traefik-generated 429 responses may
not include `Retry-After`; clients should use a conservative fallback delay.

Before deploying behind a CDN or another reverse proxy, verify Traefik's
actual peer address. Otherwise all users may share one rate-limit bucket.
Configure a narrowly trusted proxy boundary at the public edge first; never
set `forwardedHeaders.insecure=true` or derive rate-limit identity from an
untrusted `X-Forwarded-For` value. Shared NAT users can also share a bucket.
After deployment, test a burst from two independent client addresses and a
spoofed forwarded header, and inspect Traefik's router/middleware attachment.
The browser API regression check is `npm --prefix web run test:rate-limit`.

For LAN clients, use the same public domain name. Configure split DNS (your
router/DNS server resolves it to the Debian server's LAN IP) or ensure router
hairpin NAT works. This preserves a valid public TLS certificate; exposing a
second plaintext LAN endpoint would weaken the service and is deliberately not
configured.

Attachment bytes live in a private MinIO object store that the app reaches at
`http://taskitty-minio:9000`. Browsers never route attachment bytes through the
API: the service mints short-lived presigned URLs against the public host
(`MINIO_PUBLIC_ENDPOINT`, default `s3.taskitty.urage.net`) and the browser
uploads/downloads directly. Back up the store's data volume together with
`postgres-data`: a workspace snapshot without its managed attachment objects is
incomplete. The legacy `taskitty-asset-data` volume remains as a read fallback
during migration; run the one-shot `migrate-assets-to-minio` command to copy it
into the bucket (see "Attachment object store" below). Set `TASKITTY_ASSET_ROOT`
only when deliberately mounting a different legacy directory.

The object store runs as its own deployment next to the app so attachment bytes
survive app redeploys and can be managed on their own schedule. Deploy it before
the app stack on a fresh host (a freshly generated app `.env` reuses its
credentials):

```powershell
.\taskitty-server\scripts\deploy-minio.ps1
# A different storage host or assets name:
.\taskitty-server\scripts\deploy-minio.ps1 -ServerHost 203.0.113.10 -SshUser deploy -Domain app.example.com
```

It creates `~/minio` with a single-container Compose project (fresh random root
credentials in `.env` on first run, preserved afterwards), routes the S3 API at
`s3.<domain>` through the host's Traefik proxy with the same labels as the
embedded service, waits for the healthcheck, verifies the credentials against
the S3 API, and connects the container to Taskitty's private Docker network
when that deployment exists (internal endpoint `http://taskitty-minio:9000`).
The console port is never published. If an older embedded `minio` container from
a previous deployment is still running on the host, both serve the same assets
host through competing Traefik routers — stop or remove it and point
`MINIO_ENDPOINT`, `MINIO_PUBLIC_ENDPOINT`, and the S3 keys in the app's `.env`
at the standalone store.

## Browser client and public boards

Open `https://taskitty.urage.net/` for Taskitty's public welcome page and board
dashboard. The site is served directly from `/` without a `/web` subpage. Only
boards that an owner explicitly publishes appear there; the service filters
hidden lists and any disabled task fields before returning a public response.
Open `https://taskitty.urage.net/backstage` to sign in and administer workspaces.
The independently built TypeScript browser client stores its bearer token in
`sessionStorage` only, so it is cleared when the browser session ends. A signed-in
visitor sees an **Open Backstage** button on the public site; visitors without a
session do not see it. The welcome and private screens use the Taskitty
yellow/orange/blue palette, paw background, wordmark, browser favicon, and
social preview cover. The service serves Vite's root-level public files as
well as `/assets`, including `/favicon.png` and `/taskitty.png` referenced by
the browser tab and link-preview metadata. Public board links (`/?board=<id>`)
are served with per-board Open Graph and Twitter metadata: the board name
together with its workspace name as the title, and the board's description when
one is set, so chat apps preview the shared board itself; unknown or unpublished
ids keep the generic page. Social platforms cache preview
cards, so refresh the platform's preview cache after deploying metadata/image
changes. The private board screen reuses the compiled Rust Taskitty theme/font
assets and mirrors its board/list/card layout. Backstage
deliberately offers sign-in only: it never exposes a self-service account-
creation button.

Taskitty is a workspace for planning projects and managing everyday tasks. Its
boards and lists make work visible, while task details, due dates, tags, and
workflow states keep next steps clear. The public home page explains the product
and lists the boards this server's owner has chosen to share.

An owner can publish a board, choose its public title, hide individual lists,
and choose whether descriptions, tags, images, and due dates are visible. These
settings are validated against the current shared SQLite snapshot so stale list
IDs cannot silently expose a different board after a sync.

The browser console is deliberately not yet full desktop parity. It cannot
create or reorder boards/lists or edit tags, because the shared API has no
revision-safe endpoints for those operations; they must be added to the service
first. Writing raw SQLite snapshots from the browser would bypass the
desktop/Android conflict model and is unsafe. Task attachments are managed in
the task editor: existing ones list with sizes and download through short-lived
presigned GET URLs, and new uploads hash locally, stream straight to object
storage over a presigned PUT with progress reporting, then confirm before being
linked with the same revision guard as every other shared edit. Viewers see
read-only attachment lists.

The console exposes no global user directory. Owners can add a registered user
by email, change an editor/viewer role, remove a non-owner member, or delete a
workspace; the same server authorization checks apply to every operation.

## API quick start

Generate a one-time registration `curl` command with a unique account password
(nothing is written to disk). Replace `YOUR_EMAIL` before pasting it on Debian:

```powershell
npm run global-data:password
# Optional length, from 12 through 128 characters:
npm run global-data:password -- 32
```

The generated command contains the password in terminal output and shell
history. Treat it as sensitive and clear it from history after registering.

```sh
curl -X POST https://taskitty.urage.net/v1/auth/register \
  -H 'content-type: application/json' \
  -d '{"email":"me@example.com","password":"a-long-unique-password"}'

# Existing account: login issues a fresh 12-hour bearer token.
curl -X POST https://taskitty.urage.net/v1/auth/login \
  -H 'content-type: application/json' \
  -d '{"email":"me@example.com","password":"your-existing-password"}'

curl -X POST https://taskitty.urage.net/v1/documents \
  -H 'authorization: Bearer YOUR_TOKEN' -H 'content-type: application/json' \
  -d '{"collection":"notes","data":{"title":"First note"}}'
```

Both registration and login return `{ "token": "..." }`. Copy that token to
Taskitty's **Online workspace** settings. Existing tokens cannot be retrieved
from the service; log in again to issue a fresh token. Treat each token like a
password and do not paste it into tickets, source files, or chat.

Desktop and Android can also sign in directly with the same account email and
password; they exchange it over HTTPS for a short-lived token and do not save
the password. The email address is the account identifier today—there is no
separate username field, avoiding two conflicting identities per account.
The service limits repeated failed sign-ins for an account to eight attempts
per five minutes.

## Account creation is opt-in

Self-service registration is **off by default**. A fresh install does not let
visitors create accounts from the browser console, and `POST /v1/auth/register`
returns `403 Forbidden`. This keeps sign-up closed unless you explicitly open it.

Control it with the `ALLOW_REGISTRATION` environment variable (see `.env.example`).
Set it to a truthy value (`true`, `1`, `yes`, or `on`) to enable; anything else —
or leaving it unset — disables registration:

```powershell
# In your server-side .env, then redeploy/restart the service:
ALLOW_REGISTRATION=true
```

Typical first-run flow: deploy with `ALLOW_REGISTRATION=true`, create your owner
account with the generated `curl`, then set it back to `false` and redeploy so
only an administrator using the server-side provisioning flow can add further
accounts. The browser console does not show a **Create account** button, even
when registration is temporarily enabled. The flag is read at startup, so
changing it requires a restart/redeploy.

The public `GET /v1/settings` endpoint reports whether API registration is
enabled (`{ "registration_enabled": true|false }`); the browser login page does
not use that setting to expose account creation.

## Search-engine indexing is opt-in

By default the service asks search engines not to index anything it serves:
every response carries `X-Robots-Tag: noindex, nofollow`, and `/robots.txt`
returns `Disallow: /`. The header also covers API responses, attachments, and
public-board pages that a crawler might reach through a shared link.

Set `ALLOW_SEARCH_INDEXING=true` (also `1`, `yes`, or `on`) in the server-side
`.env` and restart/redeploy to drop the header and serve an `Allow: /`
`robots.txt`. The flag is read at startup.

## Reset an account password

Password reset is a privileged SSH/Docker maintenance action, deliberately not
an unauthenticated public HTTP endpoint. It asks twice for a new password and
sends it only over SSH standard input to the service container; it is never
placed in a command argument, environment file, deployment archive, or
terminal output.

```powershell
.\taskitty-server\scripts\reset-online-password.ps1 -SshUser rainer -Email you@example.com
```

After reset, sign in again in desktop or Android to store a fresh 12-hour
token. Existing tokens remain valid until their normal expiry; immediate token
revocation is not implemented yet.

The first registered account is still a `member`; administrator promotion and
domain-specific authorization intentionally wait for a defined product model.
Do not use the generic JSON-document API as a substitute for an audited
database design once the application data and sharing rules are known.

## Online workspace API

All workspace endpoints require `Authorization: Bearer YOUR_TOKEN`. Snapshots
are base64-encoded SQLite bytes (maximum 100 MiB decoded; approximately 140
MiB including the JSON upload envelope), so the wire contract stays JSON-only
while the on-device Taskitty/Unity-compatible cache remains a normal SQLite
file.

Desktop clients use binary chunk upload endpoints for snapshot creation and
replacement: uploads are staged privately in 1 MiB chunks, retried per chunk,
expire after 24 hours, and are limited to four active sessions per account so
abandoned transfers cannot reserve unbounded staging storage.
validated for complete contiguous byte coverage, then installed in one
revision-checked transaction. The older base64 snapshot endpoints remain only
for compatibility.

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `POST` | `/v1/workspaces` | Create a workspace from `{ "name", "snapshot_base64" }`; creator becomes owner. |
| `GET` | `/v1/workspaces` | List workspaces available to the signed-in user and their role/revision. |
| `GET` | `/v1/workspaces/{id}/snapshot` | Download the current snapshot and revision. |
| `PUT` | `/v1/workspaces/{id}/snapshot` | Push `{ "expected_revision", "snapshot_base64" }`; stale revisions receive `409 Conflict`. An owner may add `"force": true`. |
| `DELETE` | `/v1/workspaces/{id}` | Permanently delete an online workspace (owner only). It removes its server snapshot and memberships, never a local SQLite cache. |
| `GET/POST` | `/v1/workspaces/{id}/members` | List members or add an existing registered user as editor/viewer. |
| `PUT/DELETE` | `/v1/workspaces/{id}/members/{user_id}` | Change an editor/viewer role or remove that member (owner only). |
| `GET` | `/v1/shared-workspaces/{id}/boards` | Android's shared board index. |
| `GET` | `/v1/shared-workspaces/{id}/boards/{board_id}` | Android's board graph, including task descriptions, workflow state, tags, comment counts, and up to four previewable images per task (3 MiB each). |
| `GET` | `/v1/shared-workspaces/{id}/tasks/{task_id}` | A shared task plus the current workspace revision, used for conflict resolution. |
| `POST` | `/v1/shared-workspaces/{id}/tasks` | Revision-checked title-only shared task creation; send `expected_revision`, `list_id`, and `name`. |
| `PATCH` | `/v1/shared-workspaces/{id}/tasks/{task_id}` | Revision-checked field-level task edit. Send `expected_revision` and only fields being changed; stale edits receive `409 Conflict`. |
| `GET` | `/v1/shared-workspaces/{id}/assets` | Authenticated manifest of verified filesystem attachment objects. |
| `PUT` | `/v1/shared-workspaces/{id}/assets/{sha256}` | Owner/editor preflights one SHA-256-verified object (1 byte–50 MiB); filename does not control storage paths. |
| `GET` | `/v1/shared-workspaces/{id}/assets/{sha256}` | Authenticated attachment download with a digest integrity check. |
| `POST` | `/v1/shared-workspaces/{id}/assets/presign` | Exchange a validated `{ "hash", "byte_len", "content_type" }` triple for a short-lived presigned PUT; the browser then uploads bytes directly to MinIO. |
| `POST` | `/v1/shared-workspaces/{id}/assets/confirm` | Re-download and re-hash an uploaded object before it may enter the workspace manifest. |
| `GET` | `/v1/shared-workspaces/{id}/assets/{hash}/download-url` | Mint a short-lived presigned GET that restores the stored filename via Content-Disposition. |
| `GET/POST` | `/v1/shared-workspaces/{id}/tasks/{task_id}/attachments` | List a task's attachments or attach an existing manifest object to it. |
| `DELETE` | `/v1/shared-workspaces/{id}/tasks/{task_id}/attachments/{attachment_id}` | Detach one attachment from a task (owner/editor). |

Browser clients use the presigned flow end to end: presign locks the declared
content length and type into the upload signature, confirm re-downloads and
re-hashes the object before it may enter the manifest, and each download mints
a fresh short-lived GET. The plain `PUT`/`GET .../assets/{sha256}` routes
remain for desktop clients, which still embed attachment BLOBs in their SQLite
snapshots; do not set `attachment.filePath` to an asset hash or rely on the
manifest for a shared workspace until the planned desktop migration and
manifest-aware snapshot push/pull are deployed together. Objects that exist only
on the legacy volume are promoted into the bucket on first read, so downloads
keep working during the migration window.

## Attachment object store

Attachment bytes live in a private MinIO bucket with content-addressed keys:
workspace objects at `<workspace-id>/<sha256>` and staged browser uploads under
`staging/<upload-id>/<sha256>`. The service talks to MinIO over the internal
endpoint and only ever hands browsers short-lived, object-scoped presigned URLs
minted against the public endpoint — credentials never leave the server.

Configuration (see `.env.example`): `MINIO_ENDPOINT`, `MINIO_PUBLIC_ENDPOINT`,
`MINIO_ACCESS_KEY`, and `MINIO_SECRET_KEY` are required; `MINIO_REGION` and
`MINIO_BUCKET` default to `us-east-1` and `taskitty-attachments`. The public
host must resolve publicly with a valid TLS certificate. The standalone MinIO
deployment sets `MINIO_API_CORS_ALLOW_ORIGIN` to the app's HTTPS origin; MinIO
applies CORS server-wide and does not implement the S3 `PutBucketCors` call.
The S3 client uses path-style addressing (`<endpoint>/<bucket>/<key>`) for both
the private MinIO endpoint and browser-facing presigned URLs. This keeps the
bucket out of the hostname, which is required for Docker DNS and the configured
MinIO host.

To verify bucket access and run a temporary put/get/delete round trip, use the
commands in [Debian deployment findings](docs/debian-minio-findings.md). A
successful `/health` response alone does not prove S3 is reachable.

Maintenance commands (run against the service container):

```sh
# One-shot, digest-verified copy of the legacy volume into the bucket:
docker compose run --rm app global-data-service migrate-assets-to-minio
# Report manifest/bucket drift; add --delete-orphans to remove unreferenced objects:
docker compose run --rm app global-data-service reconcile-assets
```

The server never silently overwrites an online workspace. Editors can push only
against the revision their local cache was downloaded at; viewers are read-only;
force-push and membership changes require the workspace owner.

## Delete an online workspace

An owner can delete a workspace from the desktop or Android shared-workspace
settings. Both clients keep their local SQLite files as recoverable local data.
For server administration, the guarded script prompts for the bearer token and
requires typing `DELETE` before it calls the owner-only endpoint:

```powershell
.\taskitty-server\scripts\delete-online-workspace.ps1 -WorkspaceId YOUR-WORKSPACE-UUID
```

Pass `-ServiceUrl` only when using a non-default HTTPS deployment. The script
does not print the token.

## Desktop live upload

When an online workspace cache is active, Taskitty automatically uploads a new
card after it and any pasted-image/tag work have been saved locally. The cache's
download revision is stored alongside it and sent as `expected_revision`, so a
remote change produces a visible conflict instead of being overwritten. Local
workspaces remain entirely local, and the Settings > Online workspaces **Push**
button remains available for edits other than new-card creation.

Android first checks the lightweight workspace revision and keeps its cached
boards when it is unchanged. Shared Android task edits are queued locally and
sent as revision-checked, field-level patches; disjoint concurrent fields are
retried as a merge, while same-field edits remain visible for the user to
resolve. Desktop-originated changes still travel as opaque SQLite snapshots, so
the service cannot yet identify only their changed boards/tasks; the Android
client reloads its shared board graph only after that revision changes. A proper
desktop change feed is tracked as follow-up work rather than risking a blind
snapshot overwrite.

Desktop **Fetch** reads only the current shared-workspace revision. **Pull**
downloads a newer snapshot only when the active cache still matches the
snapshot last downloaded or successfully pushed; if both the desktop and the
service changed, Pull stops with a conflict instead of replacing either copy.
If an online workspace was deleted elsewhere, its retained desktop cache is
shown as a deleted online copy and can be selected to create a new online
workspace after the service confirms the old remote ID is absent.

In Settings > Online workspaces, enter the new shared-workspace name and choose
one of the registered **local** workspaces as its source. Taskitty uses
SQLite's backup API to copy that selected database without deleting, moving, or
requiring it to become the current workspace first. Managed online caches are
not selectable as sources, preventing accidental duplicate shared workspaces.
