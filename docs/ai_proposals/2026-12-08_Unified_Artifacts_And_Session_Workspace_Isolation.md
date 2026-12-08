# Unified Session Artifacts & Project Multi-Chat Workspace Isolation

- **Date**: 2026-12-08
- **Status**: Implemented & Verified
- **Scope**: `core/`, `app/src-tauri/`, `app/src/`

---

## 1. Background & Audit Summary

An audit of the current harness artifact management and workspace execution model surfaced two linked architectural gaps:

### 1.1 Session Artifacts Gaps
1. **Fragmented artifact systems**: Normal Chat/Project sessions rely on hardcoded bare-filename redirects in `core/src/paths.rs` plus frontend string scraping of tool call arguments; Channels have a separate git-worktree artifact API in `core/src/channel/store.rs`; Gateway has `{workspace}/artifacts/`.
2. **Broken Plan / Walkthrough preview loop**: `write_file("plan.md")` redirects to `~/.agverse/sessions/<sid>/<pid>/plan.md`, while `RightSidebar.tsx` / `DocumentTab.tsx` try to read `${activeProjectPath}/plan.md` — causing "No Implementation Plan Found".
3. **Unclickable Overview rows & broken relative paths**: `OverviewTab.tsx` renders artifact and modified-file rows with `cursor: pointer` but no `onClick` handlers; `ReviewTab.tsx` passes raw relative tool paths to Tauri `read_file`, resolving against Tauri's process CWD instead of the session CWD.
4. **Prompt-scoped artifact fragmentation**: Redirecting planning artifacts to `sessions/<sid>/<prompt_id>/plan.md` breaks cross-turn reads/edits when the user follows up in a later prompt (`prompt_2` cannot find `prompt_1`'s `plan.md`).
5. **No code-level enforcement in Plan mode**: `AgentMode::Plan` only instructs the LLM via system prompt to write planning artifacts; `ToolOrchestrator` does not reject arbitrary `write_file` targets.
6. **Project deletion leak & misleading `__adhoc_chat__` path**: `ProjectManager::delete` bypasses `SessionManager::delete` (leaking `~/.agverse/sessions/<sid>/` and DB child tables), and `__adhoc_chat__` is seeded with startup `std::env::current_dir()` instead of `~/.agverse/sessions`.

### 1.2 Multi-Chat Workspace Isolation Gaps
- Adhoc chats (`__adhoc_chat__`) already get per-session isolated directories (`~/.agverse/sessions/<session_id>/`).
- Multi-Agent Channels already provision isolated git worktrees (`~/.agverse/channels/<channel_id>/workspace`) with `Apply Back` and cleanup.
- **Project Chats**, however, all share `project.path` directly with **no worktree isolation** and **no concurrency write lease**, allowing two concurrent Build chats on the same project to clobber files and git state.

---

## 2. Target Architecture

### Phase 1: Unified Session Artifacts & Hardening

1. **Session-Scoped Artifacts Directory (`core/src/paths.rs`)**
   - `session_artifacts_dir(sid)` → `~/.agverse/sessions/<sid>/artifacts/`
   - `session_worktree_meta_dir(sid)` → `~/.agverse/worktrees/<sid>/`
   - `session_worktree_dir(sid)` → `~/.agverse/worktrees/<sid>/workspace`
   - `redirect_if_artifact` redirects bare `plan.md`, `implementation_plan.md`, `walkthrough.md`, and `task.md` into `session_artifacts_dir(sid)` whenever `session_id` is present (preserving cross-turn continuity and fallback lookup of legacy `sessions/<sid>/<pid>/` files).
   - User image attachments remain per-prompt under `sessions/<sid>/<pid>/images/`.

2. **Schema v2 (`core/src/memory/storage.rs`)**
   - Add `session_artifacts` table (`id, session_id, prompt_id, kind, name, path, relative_path, source_tool, size_bytes, created_at, updated_at`, unique on `(session_id, path)`).
   - Add session isolation metadata columns on `sessions`:
     - `workspace_mode TEXT NOT NULL DEFAULT 'direct'` (`direct` | `isolated`)
     - `isolation_kind TEXT NOT NULL DEFAULT 'none'` (`none` | `git_worktree` | `cow_clone`)
     - `worktree_branch TEXT NOT NULL DEFAULT ''`
     - `base_commit TEXT NOT NULL DEFAULT ''`
     - `source_project_path TEXT NOT NULL DEFAULT ''`

3. **Automatic Artifact Indexing & Session-Aware File Resolution (`core/src/session.rs`, `core/src/runtime/run/turn.rs`)**
   - `Run` records resolved artifact writes from `write_file` / `edit` into `session_artifacts`.
   - `SessionManager::list_artifacts(session_id)` merges DB-indexed artifacts with live discovery of `~/.agverse/sessions/<sid>/artifacts/` (so shell/script-generated reports, charts, and files also appear automatically).
   - `SessionManager::resolve_session_file_path(session_id, raw_path)` resolves bare planning artifacts, session-relative paths, and absolute paths cleanly against the session's true `cwd` and artifact directory (with legacy prompt-dir fallback).

4. **Plan Mode Write Guard (`core/src/mode.rs`, `core/src/runtime/tool_orchestrator.rs`)**
   - `AgentMode::allows_write_path(path)` enforces in Rust that `AgentMode::Plan` only permits `write_file` for the 4 bare planning artifacts (`plan.md`, `implementation_plan.md`, `walkthrough.md`, `task.md`).

5. **Cascade Cleanup & `__adhoc_chat__` Path Hygiene (`core/src/project.rs`, `app/src-tauri/src/lib.rs`)**
   - `ProjectManager::delete` delegates per-session cleanup to `SessionManager::delete` (which cleans up isolated worktrees/clones, DB child tables, and `~/.agverse/sessions/<sid>/`).
   - `__adhoc_chat__` seeds and normalizes its project path to `~/.agverse/sessions`.

6. **Frontend Artifacts Closure (`app/src/`)**
   - New IPC commands: `list_session_artifacts`, `read_session_file`.
   - `RightSidebar` & `DocumentTab` resolve plans, walkthroughs, and arbitrary session artifacts through `read_session_file` and `list_session_artifacts`, adding a dedicated clickable `Artifact` viewer tab (plus image/external open support).
   - `OverviewTab` wires `onClick` on both Artifacts rows (opens Plan / Walkthrough / Artifact viewer) and Files Changed rows (jumps to Review tab for that file).
   - `ReviewTab` loads diff context via `read_session_file` using `activeSessionId`.

### Phase 2: Shared Workspace Isolation Manager & Project Multi-Chat Isolation

1. **Shared `core/src/workspace_isolation.rs` Module**
   - Extracts and unifies git worktree management (`provision`, `list_changes`, `apply_back`, `cleanup`, `resolve_workspace_child`, symlink safety) so both `ChannelStore` and Project Chat `Session` share one tested engine.
   - **Auto-tiered isolation for `workspace_mode = isolated`**:
     1. **Git repo with valid `HEAD`** → `git worktree add -B <prefix>/<short_id> <workspace> HEAD` + `.base_commit` tracking (`IsolationKind::GitWorktree`).
     2. **Non-Git directory (or empty Git repo without commits)** → Copy-on-Write snapshot (`clonefile(2)` on macOS APFS with `fs::copy` fallback, skipping `.git`/`target`/`node_modules`/`.venv` and bounded by safety caps) + `.cow_manifest.json` baseline for exact Added / Modified / Deleted diff & Apply Back (`IsolationKind::CowClone`).
     3. **Oversized non-Git directory** → Returns an explicit, actionable error recommending `git init` or Direct mode rather than silently hanging or duplicating gigabytes.

2. **Direct-Mode Concurrency Protection (`WorkspaceLeaseManager` in `RunManager`)**
   - `RunManager` optionally attaches a shared `WorkspaceLeaseManager` (shared with `ChannelDriver` in Tauri `AppState`).
   - During `Run` execution: `Ask` / `Plan` acquire `WorkspaceAccess::Read` (parallel reads); `Build` acquires `WorkspaceAccess::Write` (exclusive write) on the run's canonical `working_dir`, honoring `CancellationToken`.
   - Direct chats on the same project serialize safely without corrupting each other; Isolated chats and Adhoc chats have distinct canonical `cwd`s and run in full parallel.

3. **Desktop Commands & UI (`app/src-tauri/`, `app/src/`)**
   - `create_session(project_id, workspace_mode?: "direct" | "isolated")`
   - `get_session_workspace_changes(session_id)`
   - `apply_session_changes_back(session_id)` (acquires Write lease on `source_project_path` while applying)
   - Sidebar project rows expose a one-click "New Isolated Chat" action alongside the standard `+` Direct chat button; isolated sessions display an isolation badge in the sidebar, branch/snapshot indicator in the chat footer, and a `Workspace Changes` + `Apply Back` panel in the Right Sidebar Review tab.
   - `ChatInput` / `useGitBranch` targets `activeSession.cwd` rather than `activeProject.path`, so isolated worktree sessions display and operate on their own worktree branch.

---

## 3. Verification Plan
- Rust unit & integration tests covering:
  - Session-scoped artifact redirect & cross-prompt continuity
  - Plan mode hard write rejection for non-artifact paths
  - `session_artifacts` DB upsert + disk discovery + cascade delete via `ProjectManager::delete`
  - `workspace_isolation`: Git worktree provision / diff / committed+uncommitted apply-back / cleanup
  - `workspace_isolation`: Non-Git CoW clone provision / baseline diff (add/modify/delete) / apply-back / cleanup / size-cap guard
  - `RunManager` workspace lease serialization for Direct Build runs & parallel Isolated runs
- Full workspace checks: `cargo check --workspace --tests`, `cargo test --workspace --lib --bins`, `cargo test -p agent_core --test integration`, `cd app && npx tsc --noEmit && npm test && npm run build`, and `./evals/run_contract.sh`.
