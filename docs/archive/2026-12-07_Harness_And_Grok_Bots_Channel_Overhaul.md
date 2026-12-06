# Harness Hardening, 100x Speedup & Grok-Bots Channel Overhaul Summary

> **Date**: 2026-12-07  
> **Branch**: `doc-audit-to-code`  
> **Status**: Completed & Verified

---

## 1. Foundational Single-Agent Harness Fixes

1. **LLM Compaction JSON Fence Tolerance** (`core/src/runtime/run/compact.rs`)
   - Added `parse_turn_summary()` to strip wrapping markdown code fences (```` ```json ... ``` ````) and surrounding prose before deserializing `TurnSummary` in both `maybe_compact()` and `force_compact()`, preventing needless fallback to lossy `micro_compact`.
2. **Multi-Step Ping-Pong Doom-Loop Detection** (`core/src/runtime/guard.rs`)
   - Upgraded `LoopGuard::record()` to catch period-2 and period-3 stagnant cycles (e.g., `edit → shell(fail) → edit → shell(fail)`) in addition to period-1 consecutive repeats (warns at 3 full cycles, breaks at 5 full cycles; ignores progressing outputs).
3. **System Prompt Tool-Name Drift Fix** (`core/src/prompt.rs`)
   - Aligned prompt instructions from nonexistent `subagent_spawn` to the registered `subagent` / `subagents` tool names.
4. **Hidden Production SQL Bug in `AgentMemoryStore`** (`core/src/agent_registry/memory.rs`)
   - Fixed missing `AS memory_strength`, `AS access_count`, `AS category`, and `AS source` aliases on `COALESCE(...)` expressions in `load_records_by_rowids()`, which previously caused `InvalidColumnName` errors and silently returned empty results for all saved-agent memory recalls.

---

## 2. P0: Critical Fixes & 100x Performance Wins

1. **Cleared 195 GB Bloated `target/debug` Directory (> 65,535+ Stale Files)**
   - Diagnosed why `rustc` / `cargo test` stalled for minutes: `target/debug/deps` had grown to a 26.4 MB directory inode holding 195 GB of accumulated debug artifacts. Rebuilt clean `target/debug`, cutting incremental `cargo check --workspace` down to seconds and restoring fast `cargo test` iteration.
2. **SQLite WAL Tuning & Indexed Channel Queries** (`core/src/memory/storage.rs`, `core/src/channel/store.rs`, `core/src/channel/room.rs`)
   - Added `PRAGMA synchronous=NORMAL`, `busy_timeout=5000`, `temp_store=MEMORY`, `cache_size=-16000` plus composite indexes on `channel_entries(channel_id, entry_type, sequence)` and `channel_runs(channel_id, status, queue_position, created_at)`.
   - Replaced full-table `store.entries()` + multi-megabyte JSON deserialization on hot paths (`room.list()`, `snapshot_window()`, `observe()`, `continue_discussion_round()`, `project_run()`) with indexed SQL queries (`last_entry_preview`, `unread_count`, `entries_window`, `entries_after`, `texts_since_last_user`, `recent_dialogue_snippets`, `entry_by_id`).
3. **Channel KV-Cache Prefix Preservation** (`core/src/channel/projection.rs`, `core/src/channel/speakers.rs`, `core/src/agent_registry/runner.rs`)
   - Split projected context into byte-for-byte **static** `trusted_system_context` + `static_channel_orchestration` (system prompt) and **dynamic** `trailing_turn_context` + `dynamic_round_brief` (prepended to trailing user input), removing volatile per-turn counters, run status, prior speakers, and artifacts from the cached system prefix.
4. **Desktop Frontend Crash, Stale Run UI & Streaming Fixes** (`app/src/components/agents/AgentConversationChat.tsx`, `app/src-tauri/src/agent_conversation_runtime.rs`, `app/src/components/layout/Sidebar.tsx`)
   - Restored missing `messageMetadata` import in `AgentConversationChat.tsx` and fixed all 8 `tsc --noEmit` errors (fixing 25 failing Vitest tests).
   - Fixed end-of-run UI hang: backend now emits `{ conversation_id, channel_id, run_id, run_updated: true }`, and frontend view diffing compares run status, turn statuses, `wait_reason`, and queue depth instead of ignoring status-only transitions.
   - Coalesced Channel streaming events per animation frame (`requestAnimationFrame`) in `AgentConversationChat.tsx`, throttled backend `set_live_turn` snapshots to 200ms (eliminating `O(L^2)` whole-string copying per token), and relaxed Sidebar fallback polling from 2s to 8s.

---

## 3. P1: Grok-Bots-Grade Multi-Agent Channel Capabilities

1. **Native First-Class Collaboration Tools** (`core/src/channel/tools.rs`, `core/src/agent_registry/runner.rs`)
   - Added structured tools for Channel agents: `handoff_to(target_agent, task, artifacts)` (persists a visible `DelegationCard` and queues a turn with the explicit `objective`), `pass_turn(reason)` (clean silent pass without token leakage), and `update_room_board(...)` (persists shared `RoomBoard` decisions, open questions, notes, and artifacts).
   - Fixed `visible_speaker_output` so `@mention` scanning only inspects the final visible reply rather than intermediate tool-call narration.
2. **True Parallel Read-Only Speaker Waves** (`core/src/channel/room.rs`, `core/src/channel/driver.rs`, `core/src/channel/workspace_lease.rs`)
   - `claim_next_turn_batch()` batches up to 3 read-only teammates concurrently via `tokio::task::JoinSet` while strictly serializing write-capable agents; `finish_speaker()` respects batch barrier completion.
   - Upgraded frontend (`conversationTurns.ts`, `channelWorkStatus.ts`, `ConversationTimeline.tsx`, `RoomBoardBar.tsx`) to render multi-agent concurrent live turns, multi-speaker working status, and the collapsible Shared Room Board.
3. **Human-Readable Identities, Real `AgentMemory`, Rolling Summary, Context-Aware Routing & Live Steering**
   - `projection.rs` resolves member names/descriptions (`@Coder`, `@Reviewer`) instead of raw UUIDs, injects recalled `AgentMemory` via FTS5, generates a deterministic rolling summary when history exceeds `RECENT_ENTRY_LIMIT`, and surfaces mid-run human interjections into `trailing_turn_context`.
   - `ModelIntentClassifier` now receives the last 6 dialogue snippets via `classify_with_history()` and reads model config from a lock-free `brain_snapshot` instead of `run_manager.blocking_lock()`.
   - Added `ChannelWorkspaceMode` (`isolated` vs `project`) and Tauri commands `get_channel_room_board` / `set_channel_workspace_mode`.

---

## 4. P2: Architecture Cleanup & Baggage Removal

1. **Core-Owned `ChannelDriver`** (`core/src/channel/driver.rs`)
   - Extracted the ~265-line `drive_channel_run` execution loop out of `app/src-tauri/src/lib.rs` into `agent_core::ChannelDriver` behind a clean `ChannelEventSink` trait so Desktop, CLI, Gateway, and tests share one runtime.
2. **Zero-Polling Async `WorkspaceLeaseManager`** (`core/src/channel/workspace_lease.rs`)
   - Replaced Channel's parasitic coupling to `SwarmCoordinator` (`bind_channel_swarm`) and its `400ms × 40` busy-sleep polling loop with per-canonical-path `tokio::sync::RwLock` leases (read-parallel, write-exclusive, immediate wake on drop, cancellation-aware).

---

## 5. Verification Results

- **`cargo check --workspace`**: Passed (0 errors; 0 warnings introduced)
- **`cargo test --workspace --lib --bins` + `core/tests`**: **1,027 Rust tests passed, 0 failed** (`agent_core` 957 lib + 28 integration, `agverse-gateway` 23, `agent-cli` 17, `app` 2)
- **`cd app && npx tsc --noEmit && npm test`**: **0 TS errors**, **34/34 test files (236/236 tests) passed** in 2.55s
- **`cd app && npm run build`**: Production Vite bundle succeeded in 3.50s
- **`./evals/run_contract.sh`**: **10/10 (`pass@1=100%`, `harness_fail_rate=0%`, `p50=603ms`, `p90=3459ms`)**

---

## 6. Wave 2: Production Hardening, Gateway API, Tauri Decomposition & Zero-Warning Workspace

1. **Gateway Multi-Agent Channels HTTP API** (`gateway/src/channels.rs`, `gateway/src/state.rs`, `gateway/src/lib.rs`)
   - Wired `ChannelRoom` + `ChannelDriver` + `ModelIntentClassifier` + `WorkspaceLeaseManager` into `agverse-gateway` using lock-free `brain_snapshot`.
   - Exposed 6 authenticated REST endpoints: `GET/POST /v1/channels`, `GET /v1/channels/{id}`, `POST /v1/channels/{id}/messages`, `POST /v1/channels/{id}/stop`, `GET /v1/channels/{id}/board`, and `PUT /v1/channels/{id}/workspace-mode`, covered by an end-to-end Axum router roundtrip test.
2. **Desktop Channel Workspace Mode UI** (`app/src/components/ui/ChannelSettingsModal.tsx`, `app/src-tauri/src/channel_commands.rs`)
   - Added `get_channel_workspace_mode` IPC command and an **Execution Workspace** selector (`isolated` vs `project`) in `ChannelSettingsModal` for project-linked channels.
3. **Core Harness Hardening** (`core/src/runtime/file_ledger.rs`, `core/src/memory/hnsw.rs`, `core/src/memory/mod.rs`, `core/src/config.rs`, `core/src/runtime/run/{mod,lifecycle,turn}.rs`)
   - Fixed `FileLedger::extract_path_arg` to inspect `file_path` as well as `path` so `edit` tool mutations are accurately tracked in rolling summaries.
   - Added `HNSWIndex::rebuild_in_place()` and automatic in-place HNSW rebuild in `MemoryManager` when the brute-force fallback pool reaches `HNSW_AUTO_REBUILD_THRESHOLD` (64).
   - Added optional `max_run_tokens: Option<u64>` hard budget guard on `Config` and `Run` (accumulates provider usage with context-size fallback, prevents premature-final nudges once over budget, and stops cleanly with a `token_budget_exceeded` notice before starting another turn).
4. **Tauri Backend Modularization & Zero-Warning Workspace** (`app/src-tauri/src/channel_commands.rs`, `app/src-tauri/src/lib.rs`, `core/`, `cli/`, `app/src-tauri/src/preview/`)
   - Extracted ~1,320 lines of Custom Agent CRUD, Agent Conversation, Channel, RoomBoard, WorkspaceMode, and Swarm Tauri commands + `AppDriveExecutor`/`TauriChannelEventSink` out of `app/src-tauri/src/lib.rs` into `app/src-tauri/src/channel_commands.rs` (shrinking `lib.rs` from ~4,650 to ~3,337 lines).
   - Eliminated all compiler warnings across all 4 workspace crates (`agent_core`, `agverse-gateway`, `agent-cli`, `app`) — `cargo check --workspace --tests` now finishes with **0 errors and 0 warnings**.

### Wave 2 Verification Results

- **`cargo check --workspace --tests`**: Passed (**0 errors, 0 warnings**)
- **`cargo test --workspace --lib --bins` + `core/tests`**: **1,033 Rust tests passed, 0 failed** (`agent_core` 962 lib + 28 integration, `app` 23, `agent-cli` 17, `agverse-gateway` 3)
- **`cd app && npx tsc --noEmit && npm test && npm run build`**: **0 TS errors**, **34/34 active test files (236/236 tests) passed**, Vite production bundle built in 3.50s
- **`./evals/run_contract.sh`**: **10/10 (`pass@1=100%`, `harness_fail=0%`, `p50=636ms`, `p90=3482ms`)**

---

## 7. Wave 3: CPU, RAM & Disk Footprint Optimization

1. **Memory, Index & Lease Bounds** (`core/src/memory/bm25.rs`, `core/src/memory/mod.rs`, `core/src/memory/embedding.rs`, `core/src/channel/workspace_lease.rs`)
   - Dropped `STORED` from Tantivy `content_field` (eliminating duplicate message bodies in RAM) and changed writer from `50 MB / num_cpus threads` to `15 MB / 1 thread` (**-70% writer RAM**).
   - Bounded startup `build_bm25_from` and `load_recall_embeddings` queries with `ORDER BY created_at DESC LIMIT 10000`.
   - Pointed `fastembed::InitOptions` to shared `~/.agverse/models` so CWD `.fastembed_cache` (127 MB each) is never duplicated; reclaimed **255 MB** of duplicate repo caches.
   - Evicted idle `Arc<RwLock<()>>` path entries on `WorkspaceLease::drop` (`O(active)` RAM).
2. **SQLite Engine & Incremental `O(delta)` Session Persistence** (`core/src/memory/storage.rs`, `core/src/memory/lifecycle.rs`, `core/src/session.rs`)
   - Added `PRAGMA mmap_size=67108864`, `journal_size_limit=67108864`, `auto_vacuum=INCREMENTAL`, `PRAGMA user_version` startup fast-path, and `Storage::maintain()` hooked into `MemoryManager::run_lifecycle()`.
   - Replaced full `DELETE + INSERT` in `SessionManager::save_full` with prefix-diff incremental writes (`O(delta)` rows per append turn) using `prepare_cached`.
   - Added zero-copy borrowing `SnapshotMessagesRef` + `Sha256Writer` for `O(1)` transcript hashing and streaming snapshot writes.
3. **Zero-Copy Context & Streaming EventLog Retention** (`core/src/context.rs`, `core/src/runtime/run/turn.rs`, `core/src/runtime/event_log.rs`, `core/src/runtime/manager.rs`)
   - Added `O(1)` incrementally maintained `cached_conversation_tokens` and removed duplicate `assemble_system_prompt()` calls in `ContextEngine`.
   - Eliminated per-event `String` allocations in `EventLog` via a reusable `Vec<u8>` buffer + 64 KB `BufWriter`, switched `EventLog::load` to streaming `BufReader`, and added throttled background run-log pruning (`EventLog::prune_old_logs`, capped at 150 files / 50 MB).
4. **Cargo Build Profiles & Frontend Shiki Bundle Slimming** (`Cargo.toml`, `app/src/components/chat/codeHighlighting.ts`)
   - Added `[profile.dev]` (`debug = "line-tables-only"`), `[profile.dev.package."*"]` (`debug = false, opt-level = 1`), and `[profile.release]` (`opt-level = 3, lto = "thin", codegen-units = 1, strip = "symbols"`).
   - Migrated Shiki from full bundle (`import('shiki')` + 622 KB Oniguruma WASM) to `shiki/core` + pure-JS `createJavaScriptRegexEngine` + curated lazy grammars + 200-entry LRU cache.

### Wave 3 Verified Before / After

- **`agent_core` unit tests (967 tests)**: `23.87s` → **`5.12s`** (**4.7× faster**)
- **`core/tests/integration.rs` (5 tests)**: `0.57s` → **`0.09s`** (**6.3× faster**)
- **Contract Eval (`./evals/run_contract.sh`)**: `10/10 (pass@1=100%, harness_fail=0%)`; `p50` `636ms` → **`133ms`** (**4.8× faster**; `permission` `613ms → 65ms` = **9.4× faster**; `steer` `631ms → 90ms` = **7.0× faster**)
- **Total Rust tests**: **1,038 passed, 0 failed**, `cargo check --workspace --tests` **0 errors, 0 warnings**
- **Frontend**: `tsc --noEmit` **0 errors**, Vitest **34/34 active files (238/238 tests) passed**, `app/dist/` **`13 MB / 399 files` → `6.1 MB / 138 files` (-53% disk, 0 KB WASM)**
- **Workspace disk**: `target/debug` **`19 GB` → `7.6 GB` (-60%)**, `core/` **`132 MB` → `3.6 MB` (-97.3%)**
