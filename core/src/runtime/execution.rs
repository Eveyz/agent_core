//! Run-scoped execution state machine.
//!
//! Distinct from [`super::state::RunState`] (run lifetime). This tracks
//! *what phase of the task* the agent is in and which step is active —
//! owned by the runtime, injected every turn, not freely rewritten by the model.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use crate::todo::{TodoList, TodoStatus};

/// Task-execution phase for a single Run (orthogonal to [`super::state::RunState`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    /// Need clarification before planning/acting.
    Clarify,
    /// Building or revising the plan (todo list).
    #[default]
    Plan,
    /// Working the locked plan step-by-step.
    Execute,
    /// Checking results / tests before Done.
    Verify,
    /// Task finished; Final answers allowed.
    Done,
}

impl std::fmt::Display for ExecutionPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clarify => write!(f, "clarify"),
            Self::Plan => write!(f, "plan"),
            Self::Execute => write!(f, "execute"),
            Self::Verify => write!(f, "verify"),
            Self::Done => write!(f, "done"),
        }
    }
}

impl ExecutionPhase {
    /// Whether the model may end the turn with text-only Final.
    pub fn allows_final(self) -> bool {
        matches!(self, Self::Done | Self::Clarify | Self::Plan)
    }

    /// Whether a full plan rewrite (`todo_write` without force) is allowed.
    pub fn allows_replan(self) -> bool {
        matches!(self, Self::Clarify | Self::Plan)
    }
}

/// Runtime-owned execution dashboard for one Run.
#[derive(Debug, Clone, Default)]
pub struct ExecutionState {
    pub phase: ExecutionPhase,
    /// Bumped when the plan is (re)written. Used to detect wipe/replan.
    pub plan_version: u32,
    /// Current step the agent must advance (todo id).
    pub active_step_id: Option<String>,
    /// Recent filesystem / tool facts (newest last, capped).
    pub artifacts: VecDeque<String>,
    /// One-shot resume hint after abort / tool failure (cleared after inject).
    pub resume_hint: Option<String>,
    /// How many times we blocked a premature Final in Execute.
    pub final_blocks: u8,
    /// Normalized text of the previous blocked premature Final, used to detect
    /// prose-regeneration loops and stop blocking early.
    pub last_blocked_final_text: Option<String>,
}

const ARTIFACT_CAP: usize = 12;
const MAX_FINAL_BLOCKS: u8 = 3;

impl ExecutionState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_artifact(&mut self, fact: impl Into<String>) {
        let fact = fact.into();
        if fact.is_empty() {
            return;
        }
        // Dedup exact repeats at the tail.
        if self.artifacts.back().map(|s| s == &fact).unwrap_or(false) {
            return;
        }
        self.artifacts.push_back(fact);
        while self.artifacts.len() > ARTIFACT_CAP {
            self.artifacts.pop_front();
        }
    }

    pub fn set_resume_hint(&mut self, hint: impl Into<String>) {
        self.resume_hint = Some(hint.into());
    }

    pub fn take_resume_hint(&mut self) -> Option<String> {
        self.resume_hint.take()
    }

    /// Sync phase + active step from the current todo list.
    pub fn sync_from_todos(&mut self, list: &TodoList) {
        self.last_blocked_final_text = None;
        if list.items.is_empty() {
            if self.phase == ExecutionPhase::Execute || self.phase == ExecutionPhase::Verify {
                self.phase = ExecutionPhase::Plan;
            }
            self.active_step_id = None;
            return;
        }

        let all_done = list.items.iter().all(|i| i.status == TodoStatus::Completed);
        if all_done {
            self.phase = if self.phase == ExecutionPhase::Done {
                ExecutionPhase::Done
            } else {
                ExecutionPhase::Verify
            };
            self.active_step_id = None;
            return;
        }

        // Prefer existing in_progress; else first ready/pending.
        let active = list
            .in_progress()
            .first()
            .map(|i| i.id.clone())
            .or_else(|| list.ready_items().first().map(|i| i.id.clone()))
            .or_else(|| {
                list.items
                    .iter()
                    .find(|i| i.status == TodoStatus::Pending)
                    .map(|i| i.id.clone())
            });

        self.active_step_id = active;
        // Incomplete work ⇒ Execute (unless clarifying). Plan only when no items.
        if self.phase != ExecutionPhase::Clarify && self.phase != ExecutionPhase::Done {
            self.phase = ExecutionPhase::Execute;
        }
    }

    /// Called after a successful plan write.
    pub fn on_plan_written(&mut self, list: &TodoList, forced: bool) {
        self.plan_version = self.plan_version.saturating_add(1);
        if !list.items.is_empty() {
            self.phase = ExecutionPhase::Execute;
            // Ensure one in_progress.
            // Caller may have already set statuses via merge.
            self.sync_from_todos(list);
            if self.active_step_id.is_none() {
                self.sync_from_todos(list);
            }
        }
        if forced {
            self.record_artifact(format!("plan rewritten (force) v{}", self.plan_version));
        } else {
            self.record_artifact(format!("plan set v{}", self.plan_version));
        }
    }

    /// Enter Verify when all todos completed; Done when verify passes (caller).
    pub fn mark_verified_done(&mut self) {
        self.phase = ExecutionPhase::Done;
        self.active_step_id = None;
    }

    pub fn enter_clarify(&mut self) {
        self.phase = ExecutionPhase::Clarify;
    }

    pub fn enter_plan(&mut self) {
        if self.phase != ExecutionPhase::Execute {
            self.phase = ExecutionPhase::Plan;
        }
    }

    /// Whether we should block a text-only Final and nudge continue.
    pub fn should_block_final(&self, list: &TodoList) -> bool {
        if self.final_blocks >= MAX_FINAL_BLOCKS {
            return false;
        }
        match self.phase {
            ExecutionPhase::Execute | ExecutionPhase::Verify => {
                !list.items.is_empty()
                    && list.items.iter().any(|i| i.status != TodoStatus::Completed)
            }
            ExecutionPhase::Done => false,
            ExecutionPhase::Clarify | ExecutionPhase::Plan => false,
        }
    }

    pub fn note_final_blocked(&mut self) {
        self.final_blocks = self.final_blocks.saturating_add(1);
    }

    /// Record a blocked text-only Final along with its visible text so a
    /// repeat regeneration on the next turn is detected and allowed through.
    pub fn note_final_blocked_text(&mut self, text: &str) {
        self.note_final_blocked();
        let normalized = normalize_prose_for_dedup(text);
        if !normalized.is_empty() {
            self.last_blocked_final_text = Some(normalized);
        }
    }

    pub fn clear_blocked_final(&mut self) {
        self.last_blocked_final_text = None;
    }

    /// True if `text` substantially duplicates the previous blocked text-only
    /// Final (e.g., model ignored the nudge and regenerated the same long draft).
    pub fn is_repeated_blocked_final(&self, text: &str) -> bool {
        let Some(prev) = self.last_blocked_final_text.as_deref() else {
            return false;
        };
        let curr = normalize_prose_for_dedup(text);
        if prev.is_empty() || curr.is_empty() {
            return false;
        }
        prose_is_near_duplicate(prev, &curr)
    }

    /// Build the Segment 7 dashboard text (phase + next + artifacts + rules).
    pub fn to_injection(&self, list: &TodoList, mode: crate::mode::AgentMode) -> String {
        use crate::mode::AgentMode;

        let mut out = String::new();
        out.push_str(&format!(
            "== EXECUTION STATE (runtime) ==\n\
             phase: {}\n\
             plan_version: {}\n",
            self.phase, self.plan_version
        ));

        let completed = list
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Completed)
            .count();
        let total = list.items.len();
        if total > 0 {
            out.push_str(&format!(
                "progress: {completed}/{total} ({:.0}%)\n",
                list.completion_rate() * 100.0
            ));
        }

        if let Some(ref id) = self.active_step_id {
            if let Some(item) = list.get(id) {
                out.push_str(&format!(
                    "NEXT: [{}] {} — {}\n",
                    item.status, item.id, item.description
                ));
            } else {
                out.push_str(&format!("NEXT: step {id}\n"));
            }
        } else {
            match mode {
                AgentMode::Ask => {
                    out.push_str(
                        "NEXT: answer with available read-only tools if needed, then respond in text\n",
                    );
                }
                AgentMode::Plan => {
                    out.push_str(
                        "NEXT: research, then write_file `plan.md` for user review (no implementation)\n",
                    );
                }
                AgentMode::Build => {
                    if total == 0 {
                        out.push_str(
                            "NEXT: act with tools now. Use todo_write only if the task is clearly multi-step \
                             (or ask_user if unclear)\n",
                        );
                    } else if list.items.iter().all(|i| i.status == TodoStatus::Completed) {
                        out.push_str("NEXT: verify results, then finish\n");
                    }
                }
            }
        }

        if let Some(ready) = list.ready_items().first() {
            if self.active_step_id.as_deref() != Some(ready.id.as_str()) {
                out.push_str(&format!(
                    "READY: [{}] {} — {}\n",
                    ready.status, ready.id, ready.description
                ));
            }
        }

        if !self.artifacts.is_empty() {
            out.push_str("Artifacts (recent):\n");
            for a in &self.artifacts {
                out.push_str(&format!("  - {a}\n"));
            }
        }

        out.push_str("Rules:\n");
        match mode {
            AgentMode::Ask => {
                out.push_str(
                    "  - Read-only Q&A. Do not invent tools. Do not attempt writes, shell, or todos.\n\
                      - Answer thoroughly, then stop. If the user wants changes, suggest Plan or Build.\n",
                );
            }
            AgentMode::Plan => {
                out.push_str(
                    "  - Research with read-only tools; deliver `plan.md` via write_file.\n\
                      - Do not edit application source or run shell. Do not use todo tools.\n\
                      - After writing the plan artifact, summarize briefly and stop for review.\n",
                );
            }
            AgentMode::Build => match self.phase {
                ExecutionPhase::Clarify => {
                    out.push_str(
                        "  - Call ask_user. Do not todo_write a full plan or mutate files yet.\n",
                    );
                }
                ExecutionPhase::Plan => {
                    out.push_str(
                        "  - Default: execute immediately with tools. Skip todo_write for simple \
                         1–2 step work (single-file edit, lookup, short command).\n\
                          - Only call todo_write when the task needs an ordered multi-step plan \
                         (3+ lasting steps, multi-file coordination, migration/feature, or /goal).\n",
                    );
                }
                ExecutionPhase::Execute => {
                    out.push_str(
                        "  - Work the NEXT step with tools. Use todo_update to advance.\n\
                          - Do NOT call todo_write to replan unless the plan is wrong (pass force=true).\n\
                          - Do NOT end with prose-only while steps remain.\n",
                    );
                }
                ExecutionPhase::Verify => {
                    out.push_str(
                        "  - Verify outcomes (tests/read). If ok, finish; if not, fix and todo_update.\n",
                    );
                }
                ExecutionPhase::Done => {
                    out.push_str("  - Task complete. Summarize briefly.\n");
                }
            },
        }

        if let Some(ref hint) = self.resume_hint {
            out.push_str(&format!(
                "NEXT ACTION OVERRIDE: {hint}\n\
                 Continue directly with tools. {}\n",
                crate::hygiene::NO_STATUS_ACKNOWLEDGEMENT
            ));
        }

        out.push('\n');
        out.push_str(&list.to_context_string());
        out
    }
}

/// Whether a tool result should be treated as a failure for UI / hooks / artifacts.
///
/// Covers explicit error prefixes and shell-style `[exit code: N]` trailers
/// (non-zero). Exit code 0 is never an error.
pub fn tool_result_is_error(result: &str) -> bool {
    if result.starts_with("Error")
        || result.starts_with("Permission denied")
        || result.starts_with("Hook vetoed")
        || result.starts_with("Aborted")
        || result.starts_with("Interrupted by user steer")
        || result.contains("aborted (guard cleanup)")
    {
        return true;
    }
    parse_exit_code(result).is_some_and(|code| code != 0)
}

/// Parse the last `[exit code: N]` marker appended by the shell tool.
pub fn parse_exit_code(result: &str) -> Option<i32> {
    let (_, after) = result.rsplit_once("[exit code: ")?;
    let digits = after.split(']').next()?.trim();
    digits.parse().ok()
}

/// Parse tool success into a short artifact fact (best-effort).
pub fn artifact_from_tool(
    name: &str,
    args_json: &str,
    result: &str,
    is_error: bool,
) -> Option<String> {
    if is_error || result.starts_with("Aborted") || result.starts_with("Interrupted by user steer")
    {
        return None;
    }
    match name {
        "write_file" | "edit" => {
            let path = extract_json_str(args_json, "path")
                .or_else(|| extract_json_str(args_json, "file_path"));
            path.map(|p| format!("{name}: {p}"))
        }
        "shell" | "bash" => {
            let cmd = extract_json_str(args_json, "command").unwrap_or_default();
            if cmd.contains("mkdir") {
                Some(format!("shell mkdir: {}", truncate(&cmd, 80)))
            } else if !cmd.is_empty() {
                Some(format!("shell ok: {}", truncate(&cmd, 60)))
            } else {
                None
            }
        }
        "todo_write" => Some("todo_write ok".into()),
        "todo_update" => {
            let id = extract_json_str(args_json, "id").unwrap_or_default();
            let status = extract_json_str(args_json, "status").unwrap_or_default();
            if id.is_empty() {
                None
            } else {
                Some(format!("todo {id} → {status}"))
            }
        }
        _ => None,
    }
}

fn extract_json_str(args: &str, key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args).ok()?;
    v.get(key)?.as_str().map(|s| s.to_string())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max).collect();
        format!("{t}…")
    }
}

fn normalize_prose_for_dedup(raw: &str) -> String {
    let stripped = crate::hygiene::strip_thinking_in_content(raw);
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn prose_is_near_duplicate(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let a_chars: Vec<char> = a.chars().take(2_000).collect();
    let b_chars: Vec<char> = b.chars().take(2_000).collect();
    let min_len = a_chars.len().min(b_chars.len());
    let max_len = a_chars.len().max(b_chars.len());
    if min_len < 32 || (min_len as f64 / max_len as f64) < 0.7 {
        return false;
    }
    // Char-trigram Jaccard similarity over the leading 2,000 chars catches
    // single-character typos (e.g. "大线" vs "大纲") across long documents.
    use std::collections::HashSet;
    let grams = |chars: &[char]| -> HashSet<[char; 3]> {
        chars.windows(3).map(|w| [w[0], w[1], w[2]]).collect()
    };
    let ga = grams(&a_chars);
    let gb = grams(&b_chars);
    let union = ga.union(&gb).count();
    if union == 0 {
        return false;
    }
    let intersection = ga.intersection(&gb).count();
    (intersection as f64 / union as f64) >= 0.75
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo::TodoItem;

    #[test]
    fn sync_picks_in_progress_then_ready() {
        let mut list = TodoList::new();
        list.add(TodoItem::new("1", "a"));
        list.add(TodoItem::new("2", "b"));
        list.update_status("1", TodoStatus::Completed).unwrap();
        list.update_status("2", TodoStatus::InProgress).unwrap();

        let mut st = ExecutionState::new();
        st.phase = ExecutionPhase::Execute;
        st.sync_from_todos(&list);
        assert_eq!(st.active_step_id.as_deref(), Some("2"));
    }

    #[test]
    fn block_final_in_execute_with_pending() {
        let mut list = TodoList::new();
        list.add(TodoItem::new("1", "a"));
        let mut st = ExecutionState::new();
        st.phase = ExecutionPhase::Execute;
        assert!(st.should_block_final(&list));
        st.phase = ExecutionPhase::Done;
        assert!(!st.should_block_final(&list));
    }

    #[test]
    fn injection_contains_phase_and_next() {
        let mut list = TodoList::new();
        list.add(TodoItem::new("1", "scaffold"));
        list.update_status("1", TodoStatus::InProgress).unwrap();
        let mut st = ExecutionState::new();
        st.phase = ExecutionPhase::Execute;
        st.plan_version = 1;
        st.sync_from_todos(&list);
        st.record_artifact("write_file: src/main.rs");
        let text = st.to_injection(&list, crate::mode::AgentMode::Build);
        assert!(text.contains("phase: execute"));
        assert!(text.contains("NEXT:"));
        assert!(text.contains("Artifacts"));
        assert!(text.contains("Do NOT call todo_write"));
    }

    #[test]
    fn continuation_hint_does_not_prompt_recovery_chatter() {
        let list = TodoList::new();
        let mut st = ExecutionState::new();
        st.set_resume_hint("Continue step 2 with tools");
        let text = st.to_injection(&list, crate::mode::AgentMode::Build);
        assert!(text.contains("NEXT ACTION OVERRIDE:"));
        assert!(!text.contains("RESUME:"));
        assert!(text.contains("no preamble or status acknowledgement"));
        assert!(!text.contains("recovery"));
    }

    #[test]
    fn empty_plan_injection_prefers_direct_action() {
        let list = TodoList::new();
        let st = ExecutionState::new();
        assert_eq!(st.phase, ExecutionPhase::Plan);
        let text = st.to_injection(&list, crate::mode::AgentMode::Build);
        assert!(text.contains("act with tools now"));
        assert!(text.contains("Skip todo_write for simple"));
        assert!(
            !text.contains("Call todo_write once with concrete steps"),
            "empty Plan phase must not mandate todo_write"
        );
        assert!(
            !text.contains("Create a plan with todo_write"),
            "empty list must not urge planning"
        );
        assert!(text.contains("No todo items."));
    }

    #[test]
    fn ask_injection_does_not_mention_todo_write() {
        let list = TodoList::new();
        let st = ExecutionState::new();
        let text = st.to_injection(&list, crate::mode::AgentMode::Ask);
        assert!(!text.contains("todo_write"));
        assert!(!text.contains("todo_update"));
        assert!(text.contains("Read-only Q&A"));
    }

    #[test]
    fn plan_injection_directs_plan_md() {
        let list = TodoList::new();
        let st = ExecutionState::new();
        let text = st.to_injection(&list, crate::mode::AgentMode::Plan);
        assert!(text.contains("plan.md"));
        assert!(!text.contains("Use todo_write"));
        assert!(text.contains("write_file"));
    }

    #[test]
    fn tool_result_is_error_detects_prefixes_and_exit_codes() {
        assert!(!tool_result_is_error("ok\n"));
        assert!(!tool_result_is_error("tests passed\n[exit code: 0]"));
        assert!(tool_result_is_error("Error: boom"));
        assert!(tool_result_is_error("Permission denied: sandbox"));
        assert!(tool_result_is_error("Aborted"));
        assert!(tool_result_is_error(
            "FAILED tests/test_surface.py\n[exit code: 1]"
        ));
        assert!(tool_result_is_error("killed\n[exit code: -1]"));
        assert_eq!(parse_exit_code("a\n[exit code: 42]\n"), Some(42));
        assert_eq!(parse_exit_code("no marker"), None);
    }

    #[test]
    fn repeated_blocked_final_detects_exact_and_near_duplicate() {
        let mut st = ExecutionState::new();
        st.phase = ExecutionPhase::Execute;
        let draft_v1 = "<think>planning</think>\n# 线性代数完整学习大线 (Comprehensive Linear Algebra)\n*设计目标：系统复习/查漏补缺，涵盖 Jordan 标准型、张量积、谱理论、矩阵函数、Kronecker 积、主子式定理等高阶内容。*";
        let draft_v2 = "<think>planning again</think>\n# 线性代数完整学习大纲 (Comprehensive Linear Algebra)\n*设计目标：系统复习/查漏补缺，涵盖 Jordan 标准型、张量积、谱理论、矩阵函数、Kronecker 积、主子式定理等高阶内容。*";
        let different = "I have updated the plan and saved the summary to linear_algebra.md with all 8 modules.";

        assert!(!st.is_repeated_blocked_final(draft_v1));
        st.note_final_blocked_text(draft_v1);
        assert!(st.is_repeated_blocked_final(draft_v1));
        assert!(st.is_repeated_blocked_final(draft_v2));
        assert!(!st.is_repeated_blocked_final(different));

        let list = TodoList::new();
        st.sync_from_todos(&list);
        assert!(!st.is_repeated_blocked_final(draft_v2));
    }
}
