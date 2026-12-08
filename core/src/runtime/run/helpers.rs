//! Run helpers — session memory, cleanup, and teardown.

use parking_lot::MutexGuard;

use crate::runtime::event::RunEvent;
use crate::runtime::supervisor::ProcessSupervisor;

use super::Run;

impl Run {
    pub(super) fn write_session_memory(&self, _final_text: &str) {
        let global_path = crate::paths::get_global_agverse_md_path();

        // If the file already exists, we do nothing. We let the Agent intelligently manage it via tools.
        if global_path.exists() {
            return;
        }

        if let Some(parent) = global_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let template = "\
# Agent Persona & Rules
- Determine the active project strictly from the current Working Directory and project-local `agverse.md` / `AGENTS.md`. Never assume a Known Projects entry is active unless cwd matches.
- Keep this global memory concise and durable (cross-project user profile, personal context, persona rules, coding conventions, and project catalog). Put repo-specific details in `{cwd}/agverse.md`.
";

        if let Err(e) = std::fs::write(&global_path, template) {
            tracing::warn!("failed to write agverse.md template: {e}");
        }
    }

    // ── Cleanup ──────────────────────────────────────────────────

    /// Cancel-path cleanup: kill all processes, abort all tasks.
    pub(super) async fn cancel_and_cleanup(&mut self) {
        // 1. Trigger cancellation (propagates to model stream + tool exec)
        self.cancel.cancel();

        // 2. Abort all background tasks (subagent, memory consolidation, etc.)
        self.join_set.abort_all();
        while self.join_set.join_next().await.is_some() {}

        // 3. Kill all child processes
        {
            let mut sup: MutexGuard<'_, ProcessSupervisor> = self.supervisor.lock();
            sup.kill_all();
        }

        // 4. Drop all pending approvals (resolvers get a dropped error)
        self.approval_resolver.clear();
        self.input_resolver.clear();

        // 5. Cancel all remaining steering messages (notify frontend)
        let cancelled = self.steering.close();
        for entry in cancelled {
            self.emit(RunEvent::SteerCancelled {
                steer_id: entry.id,
                reason: "Run cancelled".to_string(),
            });
        }
    }

    /// Final cleanup (called on all exit paths, idempotent).
    pub(super) fn cleanup_on_exit(&mut self) {
        // Persist any skill activation/deactivation from the final turn.
        self.persist_active_skills_if_changed();

        // Kill any remaining processes (idempotent if already killed)
        {
            let mut sup: MutexGuard<'_, ProcessSupervisor> = self.supervisor.lock();
            sup.kill_all();
        }

        // Abort any remaining tasks
        self.join_set.abort_all();

        // Drop pending approvals
        self.approval_resolver.clear();
        self.input_resolver.clear();

        // Cancel any remaining steering messages (normal completion path
        // where steer messages were queued but the run hit max iterations
        // or otherwise stopped before injecting them).
        let cancelled = self.steering.close();
        for entry in cancelled {
            self.emit(RunEvent::SteerCancelled {
                steer_id: entry.id,
                reason: "Run ended".to_string(),
            });
        }
    }
}
