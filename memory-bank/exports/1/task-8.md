# Task: Improve public and private board browser layout and scrolling (id=8)

> Exported from Taskitty at `2026-10-10T18:37:40.960Z`.

- **State:** done
- **List:** Done (id=1)
- **Added:** 2026-10-10T18:33:35.953Z

## Description

Make Taskitty Server public and private board pages use the full available viewport, provide clear horizontal list and vertical card scrolling, and improve responsive board controls and card readability. Preserve public redaction and private revision/auth behavior. Verify TypeScript/Vite build and inspect layout at desktop and mobile widths where possible.

## Comments (2)

> **Rainer** — 2026-10-10T18:37:30.911Z
> Implemented in local commit db3e535. Public boards and private board browser now occupy the available viewport, use horizontal list scrolling and independent vertical card scrolling with styled scrollbars, and offer accessible left/right list controls. Private workspaces display one selected board at a time; owner publishing settings are collapsible. TypeScript check, Vite production build, and git diff --check passed. No live browser, mobile viewport, authenticated session, or deployed service visual test was run.

> **Rainer** — 2026-10-10T18:37:32.872Z
> Cause: Hosted public and private board pages were constrained to a 1120px document layout. Private lists had a 620px maximum height and all boards were stacked vertically; public cards used a separate basic layout.
> Solution: Moved both board screens to full-viewport shells with Rust-like list/card presentation, independent scroll regions, scrollbar styling, list navigation controls, and a one-board-at-a-time private picker. Kept publishing settings in an owner-only collapsible panel.
> Troubles: Vite initially could not write its temporary config under the sandbox; the authorized local build succeeded with elevated filesystem access.
> Findings: Local TypeScript and Vite build passed. The change does not alter server authorization, public redaction, or revision-fenced writes. Browser rendering and deployed behavior remain unverified.

