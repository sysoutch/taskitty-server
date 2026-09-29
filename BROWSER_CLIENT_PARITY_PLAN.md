# Taskitty shared browser client plan

## Repository layout after the suite move (2026-09-29)

`taskitty-suite/` is a convenience folder containing three independent source
repositories: `taskitty-rust/` (desktop), `taskitty-android/` (Android), and
`taskitty-server/` (the self-hosted service and hosted browser frontend).
Each has its own source, build, release, and deployment lifecycle. Server
deployment packages only `taskitty-server/`; it must never package or build the
desktop or Android repositories. The remote deployment directory remains
`~/taskitty-global-data-service` for now so existing Docker Compose volume names
and production data remain attached; changing it needs an explicit volume/data
migration.
## Deployment and runtime boundary

Taskitty has two products to release, with different deployment targets:

- **Taskitty Rust desktop app** is installed and runs on each user's own
  computer. Many users can each run their own desktop client. Local workspaces
  remain usable without a server connection.
- **Global Data Service + web frontend** is deployed by one user/team to their
  Debian server. It provides the shared online workspaces, API, and browser UI
  for that deployment. Each person can choose to access an online workspace
  from the desktop app, Android app, or directly through the hosted frontend;
  they can use one client or switch among them. Multiple users and client types
  can connect to the same hosted service and collaborate, subject to workspace
  permissions.

The desktop product does not run on, or get served by, the Debian server. It
connects to the service over HTTPS only for online-workspace operations; this
optional connection does not make the service a dependency for local/offline
desktop work. These products also remain independent source/build repositories
and release artifacts. If the service later serves a Leptos/WASM UI, it receives
a versioned built artifact; the Debian deployment does not build or import the
desktop application's source code.

## Goal

Make the same-origin service UI a capable client for a shared Taskitty
workspace, while retaining the service revision fence that prevents one client
from replacing another client's work.

## Shipped baseline

- Sign-in only, with the access token held only in browser `sessionStorage`.
  Browser self-registration is intentionally absent; account provisioning stays
  under the server administrator's explicit registration policy.
- Workspace discovery, member management, and owner-only workspace deletion.
- Board/list/task browsing with descriptions, tags, image previews, workflow
  flags, dates, and comment counts.
- Owner/editor task creation and field-level task editing. Saves carry the
  expected workspace revision and show a conflict instead of overwriting a
  concurrent change.
- Taskitty yellow/orange/blue palette, paw motif, and responsive board layout.

## Required service work before browser parity

The browser must never write a raw SQLite snapshot. Each mutation needs a
dedicated authenticated API that changes the authoritative snapshot only when
the caller's expected revision still matches.

1. Boards and lists: create, rename, archive/delete, reorder, move lists
   between boards, and configure workflow routing.
2. Tasks: move/reorder, delete/restore, members, colors, estimates, recurrence,
   checklists/todos, milestones, and richer status fields.
3. Collaboration: comments, members/profiles, board membership, and audit
   attribution.
4. Tags: create, edit, delete, and assign/unassign.
5. Attachments: implement the filesystem object-store plan in
   `ATTACHMENT_OBJECT_STORE_PLAN.md`; browser uploads must use object hashes,
   not SQLite BLOB/base64 payloads.
6. Conflicts: return the current entity/revision on a 409 where possible. The
   client can retry only non-overlapping field changes; overlapping fields must
   be shown to the person for a deliberate choice.

## Client milestones

1. **Transitional:** the standalone `web/` TypeScript/Vite client is split into
   API, public-board, and Backstage modules and builds inside the service image.
   It is served at `/`, with `/backstage` as its private entry. Its board screen
   now uses the Rust Taskitty theme stylesheet, typography, board header, list
   columns, and card layout. Keep this client focused on the service-specific
   public landing page and safety-critical features while the shared Rust UI
   path below is evaluated; do not grow a second implementation of the entire
   desktop feature set.
2. Add task detail, comments, tags, checklist, and attachment panels first;
   these make the board usable without changing board topology.
3. Add board/list administration and drag/drop only after revision-safe move
   APIs exist.
4. Add accessible keyboard interactions, mobile layout tests, and an
   authenticated browser smoke suite against a disposable workspace.

## Public-board extension (2026-09-29)

The service now has a separate public-dashboard requirement. This is an
intentional exception to the former rule against unauthenticated boards:
publication must be owner-controlled, opt-in per board, use opaque public IDs,
and filter hidden lists plus every disabled field before a response leaves the
service. The public dashboard and backstage UI remain independent TypeScript
service assets; they never import Taskitty Rust source.

## Non-goals and safety rules

- No global user directory or unauthenticated private boards. A public board
  exists only through explicit owner publication and its filtered public route.
- No token in localStorage, URLs, exports, or server logs.
- No direct SQLite download/edit/upload from a browser.
- Do not prefetch attachment objects during workspace/board load or pull.
  Download them only after an explicit user action, with hash verification.
- Browser build/static checks do not prove deployed HTTPS, authentication,
  WebView/browser rendering, or real concurrent edits.

## Reusing the Rust Taskitty UI

The desktop UI is the right long-term source for browser parity, but its Leptos
views cannot currently be served unchanged by this service. The frontend entry
point describes itself as Tauri-backed, and `frontend/src/ipc.rs` dispatches
operations through `window.__TAURI__.core.invoke`; the board UI also depends on
local database commands and workspace-specific behavior. The server's revision-
fenced HTTP API is a different backend contract. Loading the existing desktop
WASM bundle on the server would therefore fail on data access and writes even
though both clients run in a browser engine.

Recommended path:

1. Extract a frontend-facing backend interface for board/list/task reads and
   writes, comments, settings, and attachments. Keep view state and components
   in the Leptos frontend; move Tauri command calls behind one adapter.
2. Implement a Tauri adapter that preserves local workspace behavior and an
   authenticated HTTP adapter that maps the service's revisioned endpoints.
   Carry expected revisions through every server mutation and keep conflict
   responses visible in the shared UI.
3. Build the Leptos frontend as a standalone WASM/static artifact that does not
   require `window.__TAURI__`. Publish that versioned artifact separately and
   let the service deploy/serve it without importing Taskitty repository source.
4. Move browser screens in phases, beginning with public landing/Backstage and
   board browsing, then task editing and comments, then only operations for
   which revision-safe HTTP endpoints exist. Keep unsupported local-only
   features unavailable in HTTP mode rather than changing their semantics.

This keeps the two source repositories independent while allowing them to ship
the same Rust/Leptos interface as a built artifact. The current TypeScript
board is a visual bridge, not a claim that the full clients are identical.

## Audit after the current implementation (2026-09-29)

- Done: public-dashboard/backstage routing, owner-controlled publication and
  response redaction, modular TypeScript client foundation, login/session
  handling, restored Taskitty paw/palette styling across the welcome and
  Backstage screens, root URL serving, public product introduction, workspace
  discovery, public settings forms, private board/task browsing, revision-fenced
  task editing, and revision-fenced comment creation.
- Fixed: shared-board detail queries now follow Taskitty's actual `comment`
  schema (which has no soft-delete column); previously the comment count query
  made populated boards fail to load.
- Done: copied Taskitty's text logo, cat favicon, social preview cover, and
  compiled Rust theme CSS/font into the service's static public assets. The
  shared board browser now follows the Rust board/list/card visual structure.
- Still required for browser parity: task creation, tag, checklist, member,
  board/list, and attachment APIs plus their UI; keyboard/mobile/browser smoke
  coverage.
- Attachment sync now protects existing desktop shared-workspace pushes by
  uploading missing managed hashes first and rejecting unmanifested snapshot
  keys server-side. Pull/download, Android support, and browser uploads remain
  separate unimplemented phases.

## Leptos reuse spike (2026-09-29)

- Done in the Taskitty Rust repository: extracted the browser fetch/JSON
  transport and Tauri-host detection from `frontend/src/ipc.rs` into
  `frontend/src/backend.rs`. The existing Leptos views keep using their typed
  IPC facade, and the local browser-preview routes remain unchanged. This is a
  transport seam, not yet the global-data-service adapter.
- Verified: `cargo check -p taskitty-frontend --target wasm32-unknown-unknown`
  passes. Existing warnings in the frontend remain; this check does not prove
  that a hosted-service session can load or mutate a board.
- Contract audit: the local Rust preview API returns `taskitty-model` shapes
  and supports bounded per-list paging. The service's legacy compact board
  route eagerly embeds preview image bytes and its task patch covers only a
  limited set of fields. Those are not interchangeable contracts.
- Added authenticated service reads at
  `/v1/shared-workspaces/{id}/boards/{board_id}/layout` and
  `/v1/shared-workspaces/{id}/lists/{list_id}/tasks`. Layout returns list
  counts and board/tag metadata; task rows are capped at 100 per request, carry
  the workspace revision, and omit attachment bytes. The TypeScript service
  client now has typed methods for these routes. The Backstage renderer has not
  yet migrated to them; they provide a safer read contract for the Leptos
  adapter.
- Before the Leptos bundle can replace the private TypeScript client, add
  explicit attachment fetches and revision-fenced APIs for every enabled
  mutation. The Rust adapter must preserve the service revision on edits, use
  the layout/page endpoints, discard or reload pages if revisions differ, and
  render a 409 as a user-resolvable conflict.
- Auth handoff also needs an explicit design: the current Backstage sign-in
  stores its short-lived token in `sessionStorage`, while the Leptos frontend
  currently has no service-session provider. Do not copy that token to
  `localStorage`, the URL, or a workspace snapshot.
- Keep the public landing page and service authentication shell independent of
  the Rust source tree. The eventual deployment artifact should be a versioned
  static WASM bundle produced by Taskitty Rust; the service repository should
  only serve that artifact and its matching CSS/assets.
- Hosted asset delivery fix: the Rust service now serves Vite `dist/` root
  files as well as `/assets`, including `/favicon.png`, `/taskitty.png`,
  `/taskitty-text.png`, and the shared theme stylesheet at the paths already
  referenced by the frontend HTML.
- Replaced the temporary yellow `t` plus plain-text navigation treatment with
  the real blue/orange Taskitty paw wordmark on the public header/footer and
  both signed-out and signed-in Backstage headers. The larger home-page hero
  continues to use the same artwork.
- Public navigation now shows **Open Backstage** only for an unexpired,
  well-formed browser session. Public and Backstage routes share that check;
  expired or malformed session tokens are removed and render the sign-in state,
  never an authenticated control.
