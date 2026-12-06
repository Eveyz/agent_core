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
