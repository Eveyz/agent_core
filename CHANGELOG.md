# Changelog

All notable changes to Agverse are documented here, following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The project is
still pre-1.0 (`0.1.0`); APIs and UI may change between releases.

## [Unreleased]

### Added

- One shared Rust runtime (`agent_core`) behind four surfaces: Tauri desktop
  app, `ageverse` CLI (REPL/TUI/oneshot), and the `agverse-gateway` HTTP
  control plane (Axum).
- KV-cache-aware context engine: frozen system prefix, trailing per-turn
  injection, cache hit/miss telemetry, and a per-run `max_run_tokens` budget.
- Dual-track history (lean model window vs full transcript), 5-stage
  compression with cache-friendly chunked drop, and doom-loop detection.
- Layered memory (Core / Recall with BM25 + auto-rebuilding HNSW + optional
  ONNX embeddings / Archival) plus `~/.agverse/agverse.md`.
- Layered permission policy (sandbox → modes → rules) with five-tier human
  approvals (once / session / project / global, plus prefix-scoped grants).
- Durable runs: crash-friendly sessions, SQLite WAL storage, append-only
  run logs.
- MCP client and on-disk skill packs with live refresh.
- Multi-agent channels: coordinator routing, native `handoff_to` /
  `pass_turn` / `update_room_board` tools, shared Room Board, parallel
  read-only speaker waves, mid-run human steering, and isolated/project
  workspace modes under a per-path async workspace lease.
- Durable agent workflows with an authoring studio, `@workflow` mentions,
  pinned revisions, signals/timers, and recovery semantics.
- Eval harness (contract/golden suites) and a Harbor benchmark adapter.
- Quality gates: CI workflow (Rust tests, per-crate clippy ratchet with
  `agverse-gateway` locked warning-free, rustfmt ratchet on changed files,
  frontend typecheck+tests, docs-index check) and a seconds-level
  pre-commit hook (`.githooks/pre-commit`).

### Changed

- Legacy `Agent` execution path removed; all surfaces now run on the
  Brain → RunManager → Run architecture.
- Frontend chat/agents/shell overhaul: queued messages, Streamdown stack
  replaced, ModalDialog-based dialogs, provider settings studio, schedules
  cadence builder, workflow step editors, review diff viewer.
- Repository hygiene: machine-local state (`.workbuddy/`, `.antigravitycli/`,
  editor backups) untracked and gitignored; sample config added as
  `config.example.toml`; merged feature branches deleted (only `main` and
  the active development branch remain).

### Fixed

- CLI approval-key test aligned with the project permission tier
  (`5` = allow-for-project, `6` = allow-always-global).
- Session deletion now threads an explicit `agverse.md` path through child
  recursion; deleting a workflow also deletes its authoring revisions.
- Channel driver emits a run-updated signal before spawning parallel
  read-only speaker waves so frontend live buckets activate immediately.
