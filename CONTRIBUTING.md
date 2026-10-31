# Contributing

Thanks for your interest in Taskitty. It is an alpha project, so please open an
issue to discuss larger changes before starting on them.

## Getting started

You need Rust (stable) and Node.js 20+. Docker is used for a local PostgreSQL and
MinIO stack; copy `.env.example` to `.env` and replace every placeholder.

```bash
cargo test
cd web && npm ci && npm run build
```


## Before you open a pull request

- Run the checks above; CI runs the same ones.
- Keep changes small and focused, and add tests for behaviour changes.
- Never commit secrets, `.env` files, keystores, database snapshots, or a local
  `taskitty.json`.
- Changes touching authentication, networking, uploads, shared workspaces or
  storage should explain their security impact.

By contributing you agree that your work is released under the MIT licence.
