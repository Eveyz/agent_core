//! RAII guards that guarantee every `Start` event is paired with an `End`
//! event, even when the code between them returns `Err` early or panics.
//!
//! This structurally eliminates orphaned spinners / dangling states on the
//! frontend (the "Thinking..." bug). Instead of remembering to emit the End
//! event on every error path, the guard emits it automatically in `Drop`.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Callback invoked when the guard drops without being explicitly completed.
type OnDrop<E> = Arc<dyn Fn() -> E + Send + Sync>;

/// RAII guard that emits a terminal event on drop if not completed.
///
/// Construct it right after emitting a `Start` event. Call `.complete()`
/// (and emit the normal `End` event yourself) on the success path. If the
/// function returns `?` early or panics, `Drop` fires the `on_incomplete`
/// closure, which should emit the `End(Error)` event.
pub struct EventGuard<E> {
    completed: bool,
    on_incomplete: OnDrop<E>,
}

impl<E> EventGuard<E> {
    /// Create a guard. `on_incomplete` is called in `Drop` **only if**
    /// `complete()` was never called.
    pub fn new<F>(on_incomplete: F) -> Self
    where
        F: Fn() -> E + Send + Sync + 'static,
    {
        Self {
            completed: false,
            on_incomplete: Arc::new(on_incomplete),
        }
    }

    /// Mark the guard as successfully completed so `Drop` becomes a no-op.
    pub fn complete(&mut self) {
        self.completed = true;
    }
}

impl<E> Drop for EventGuard<E> {
    fn drop(&mut self) {
        if !self.completed {
            (self.on_incomplete)();
        }
    }
}

/// Decision returned by [`LoopGuard`] after observing a tool call result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopAction {
    Continue,
    Warn(String),
    Break(String),
}

#[derive(Debug, Clone)]
struct LoopCallRecord {
    tool_name: String,
    args_hash: u64,
    is_error: bool,
    output_hash: u64,
}

/// Detects repetitive, non-progressing tool call loops at runtime.
///
/// Tracks recent `(tool_name, canonical_args_hash, is_error, output_hash)` calls:
/// - Period-1: `>= 3` consecutive identical calls with `is_error == true` OR identical
///   output hash returns [`LoopAction::Warn`]; `>= 6` returns [`LoopAction::Break`].
/// - Period-2 / Period-3 ping-pong cycles (e.g. `edit -> test(fail) -> edit -> test(fail)`):
///   `>= 3` consecutive identical full cycles returns [`LoopAction::Warn`]; `>= 5` returns
///   [`LoopAction::Break`].
#[derive(Debug, Clone)]
pub struct LoopGuard {
    recent: VecDeque<LoopCallRecord>,
    warn_threshold: usize,
    break_threshold: usize,
    cycle_break_threshold: usize,
    max_history: usize,
}

impl Default for LoopGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopGuard {
    pub const DEFAULT_WARN_THRESHOLD: usize = 3;
    pub const DEFAULT_BREAK_THRESHOLD: usize = 6;
    pub const DEFAULT_CYCLE_BREAK_THRESHOLD: usize = 5;

    pub fn new() -> Self {
        Self {
            recent: VecDeque::new(),
            warn_threshold: Self::DEFAULT_WARN_THRESHOLD,
            break_threshold: Self::DEFAULT_BREAK_THRESHOLD,
            cycle_break_threshold: Self::DEFAULT_CYCLE_BREAK_THRESHOLD,
            max_history: 64,
        }
    }

    pub fn record(
        &mut self,
        tool_name: &str,
        args_json: &str,
        is_error: bool,
        output: &str,
    ) -> LoopAction {
        let record = LoopCallRecord {
            tool_name: tool_name.to_string(),
            args_hash: canonical_args_hash(args_json),
            is_error,
            output_hash: hash_output(output),
        };
        self.recent.push_back(record);
        while self.recent.len() > self.max_history {
            self.recent.pop_front();
        }

        let Some(latest) = self.recent.back() else {
            return LoopAction::Continue;
        };

        let error_streak = if latest.is_error {
            self.recent
                .iter()
                .rev()
                .take_while(|r| {
                    r.tool_name == latest.tool_name && r.args_hash == latest.args_hash && r.is_error
                })
                .count()
        } else {
            0
        };

        let same_output_streak = self
            .recent
            .iter()
            .rev()
            .take_while(|r| {
                r.tool_name == latest.tool_name
                    && r.args_hash == latest.args_hash
                    && r.output_hash == latest.output_hash
            })
            .count();

        let streak = error_streak.max(same_output_streak);
        if streak >= self.break_threshold {
            return LoopAction::Break(format!(
                "Loop guard stopped execution: tool '{}' repeated identically {} consecutive times without progress.",
                latest.tool_name, streak
            ));
        }
        if streak >= self.warn_threshold {
            let detail = if latest.is_error {
                "and it keeps failing"
            } else {
                "with identical output"
            };
            return LoopAction::Warn(format!(
                "[System] Loop guard warning: you have called '{}' with the same arguments {} times in a row ({detail}). Stop repeating this call and try a different approach or different arguments.",
                latest.tool_name, streak
            ));
        }

        // Check multi-step ping-pong cycles (period 2 and period 3), e.g.:
        // `edit -> shell(test fails) -> edit -> shell(test fails) -> ...`
        let n = self.recent.len();
        for period in 2..=3usize {
            if n < period * self.warn_threshold {
                continue;
            }
            let tail_start = n - period;
            // Count how many consecutive full blocks of length `period` at the tail
            // match the latest block.
            let mut cycles = 1usize;
            while n >= period * (cycles + 1) {
                let prev_start = n - period * (cycles + 1);
                let block_matches = (0..period).all(|offset| {
                    records_stagnantly_equal(
                        &self.recent[tail_start + offset],
                        &self.recent[prev_start + offset],
                    )
                });
                if block_matches {
                    cycles += 1;
                } else {
                    break;
                }
            }
            if cycles >= self.warn_threshold {
                let chain = (0..period)
                    .map(|offset| self.recent[tail_start + offset].tool_name.as_str())
                    .collect::<Vec<_>>()
                    .join(" → ");
                if cycles >= self.cycle_break_threshold {
                    return LoopAction::Break(format!(
                        "Loop guard stopped execution: tool cycle ({chain}) repeated identically {cycles} consecutive times without progress."
                    ));
                }
                return LoopAction::Warn(format!(
                    "[System] Loop guard warning: you have repeated the {period}-step tool cycle ({chain}) {cycles} times in a row without progress. Step back, reconsider your diagnosis, and try a different approach."
                ));
            }
        }

        LoopAction::Continue
    }

    /// Reconstruct loop state from the active user turn in `messages` and evaluate
    /// the latest `current_batch_len` tool calls.
    pub fn evaluate_transcript_turn(
        messages: &[crate::types::Message],
        current_batch_len: usize,
    ) -> LoopAction {
        if current_batch_len == 0 {
            return LoopAction::Continue;
        }
        let start = messages
            .iter()
            .rposition(|m| m.role == crate::types::Role::User)
            .map(|i| i + 1)
            .unwrap_or(0);

        let mut calls_by_id: HashMap<&str, (&str, &str)> = HashMap::new();
        let mut records: Vec<(&str, &str, bool, &str)> = Vec::new();
        for msg in &messages[start..] {
            match msg.role {
                crate::types::Role::Assistant => {
                    if let Some(ref calls) = msg.tool_calls {
                        for c in calls {
                            calls_by_id.insert(
                                c.id.as_str(),
                                (c.function.name.as_str(), c.function.arguments.as_str()),
                            );
                        }
                    }
                }
                crate::types::Role::Tool => {
                    let (name, args) = msg
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| calls_by_id.get(id).copied())
                        .unwrap_or((msg.name.as_deref().unwrap_or(""), ""));
                    let output = msg.content.as_deref().unwrap_or("");
                    let is_error = crate::runtime::execution::tool_result_is_error(output);
                    records.push((name, args, is_error, output));
                }
                _ => {}
            }
        }

        if records.is_empty() {
            return LoopAction::Continue;
        }
        let split = records.len().saturating_sub(current_batch_len);
        let mut guard = Self::new();
        for &(name, args, is_error, output) in &records[..split] {
            let _ = guard.record(name, args, is_error, output);
        }

        let mut action = LoopAction::Continue;
        for &(name, args, is_error, output) in &records[split..] {
            let next = guard.record(name, args, is_error, output);
            action = match (action, next) {
                (LoopAction::Break(msg), _) | (_, LoopAction::Break(msg)) => {
                    LoopAction::Break(msg)
                }
                (LoopAction::Warn(msg), _) | (_, LoopAction::Warn(msg)) => LoopAction::Warn(msg),
                _ => LoopAction::Continue,
            };
        }
        action
    }
}

fn records_stagnantly_equal(a: &LoopCallRecord, b: &LoopCallRecord) -> bool {
    a.tool_name == b.tool_name
        && a.args_hash == b.args_hash
        && ((a.is_error && b.is_error) || (!a.is_error && !b.is_error && a.output_hash == b.output_hash))
}

/// Streamingly hash a JSON `Value` in canonical (sorted-key) order without
/// deep-cloning the `Value` tree or allocating an intermediate JSON `String`.
fn hash_value_canonical<H: Hasher>(val: &Value, state: &mut H) {
    match val {
        Value::Null => 0u8.hash(state),
        Value::Bool(b) => {
            1u8.hash(state);
            b.hash(state);
        }
        Value::Number(n) => {
            2u8.hash(state);
            if let Some(i) = n.as_i64() {
                0u8.hash(state);
                i.hash(state);
            } else if let Some(u) = n.as_u64() {
                1u8.hash(state);
                u.hash(state);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(state);
                f.to_bits().hash(state);
            }
        }
        Value::String(s) => {
            3u8.hash(state);
            s.hash(state);
        }
        Value::Array(arr) => {
            4u8.hash(state);
            arr.len().hash(state);
            for item in arr {
                hash_value_canonical(item, state);
            }
        }
        Value::Object(map) => {
            5u8.hash(state);
            map.len().hash(state);
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            for k in keys {
                k.hash(state);
                hash_value_canonical(&map[k], state);
            }
        }
    }
}

fn canonical_args_hash(args_json: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match serde_json::from_str::<Value>(args_json) {
        Ok(val) => {
            hash_value_canonical(&val, &mut hasher);
        }
        Err(_) => {
            args_json.trim().hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn hash_output(output: &str) -> u64 {
    // Strip spill-path trailer containing per-call IDs so identical huge spilled
    // outputs still hash identically when reconstructed from transcripts.
    let normalized = output
        .split("\n[Full output spilled to '")
        .next()
        .unwrap_or(output);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    normalized.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn fires_on_drop_when_not_completed() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();
        {
            let _guard = EventGuard::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            // dropped here without complete()
        }
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn does_not_fire_when_completed() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();
        {
            let mut guard = EventGuard::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            guard.complete();
        }
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn fires_on_early_return() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();
        fn might_fail(c: Arc<AtomicUsize>) -> Result<(), ()> {
            let _guard = EventGuard::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            Err(())?; // early return — guard drops without complete()
            Ok(())
        }
        let _ = might_fail(c);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn loop_guard_warns_at_3_and_breaks_at_6_on_errors() {
        let mut guard = LoopGuard::new();
        // Canonical JSON key ordering should collapse to the same args hash.
        assert_eq!(
            guard.record("shell", r#"{"command":"ls","cwd":"/a"}"#, true, "err 1"),
            LoopAction::Continue
        );
        assert_eq!(
            guard.record("shell", r#"{"cwd":"/a","command":"ls"}"#, true, "err 2"),
            LoopAction::Continue
        );
        assert!(matches!(
            guard.record("shell", r#"{"command":"ls","cwd":"/a"}"#, true, "err 3"),
            LoopAction::Warn(_)
        ));
        assert!(matches!(
            guard.record("shell", r#"{"command":"ls","cwd":"/a"}"#, true, "err 4"),
            LoopAction::Warn(_)
        ));
        assert!(matches!(
            guard.record("shell", r#"{"command":"ls","cwd":"/a"}"#, true, "err 5"),
            LoopAction::Warn(_)
        ));
        assert!(matches!(
            guard.record("shell", r#"{"command":"ls","cwd":"/a"}"#, true, "err 6"),
            LoopAction::Break(_)
        ));
    }

    #[test]
    fn loop_guard_warns_and_breaks_on_identical_non_error_outputs_only() {
        let mut guard = LoopGuard::new();
        // Changing outputs on non-error calls must not trigger a loop warning.
        for i in 0..8 {
            assert_eq!(
                guard.record("read_file", r#"{"path":"log.txt"}"#, false, &format!("line {i}")),
                LoopAction::Continue
            );
        }

        // Identical non-error outputs trigger at 3 (Warn) and 6 (Break).
        for step in 1..=6 {
            let action = guard.record("read_file", r#"{"path":"same.txt"}"#, false, "unchanged");
            match step {
                1 | 2 => assert_eq!(action, LoopAction::Continue),
                3..=5 => assert!(matches!(action, LoopAction::Warn(_))),
                6 => assert!(matches!(action, LoopAction::Break(_))),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn loop_guard_evaluate_transcript_resets_at_user_message() {
        use crate::types::{FunctionCall, Message, ToolCall};

        let make_turn = |id: &str| {
            let call = ToolCall {
                id: id.into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "shell".into(),
                    arguments: r#"{"command":"false"}"#.into(),
                },
            };
            (
                Message::assistant_with_tools("", vec![call]),
                Message::tool(id.into(), "Error: failed".into(), Some("shell".into())),
            )
        };

        let mut msgs = vec![Message::user("first")];
        for i in 0..2 {
            let (a, t) = make_turn(&format!("c{i}"));
            msgs.push(a);
            msgs.push(t);
        }
        assert_eq!(
            LoopGuard::evaluate_transcript_turn(&msgs, 1),
            LoopAction::Continue
        );

        let (a3, t3) = make_turn("c2");
        msgs.push(a3);
        msgs.push(t3);
        assert!(matches!(
            LoopGuard::evaluate_transcript_turn(&msgs, 1),
            LoopAction::Warn(_)
        ));

        // New user turn resets the streak.
        msgs.push(Message::user("new prompt"));
        let (a4, t4) = make_turn("c3");
        msgs.push(a4);
        msgs.push(t4);
        assert_eq!(
            LoopGuard::evaluate_transcript_turn(&msgs, 1),
            LoopAction::Continue
        );
    }

    #[test]
    fn loop_guard_detects_period_2_ping_pong_cycle() {
        let mut guard = LoopGuard::new();
        for cycle in 1..=5 {
            let a1 = guard.record("edit", r#"{"file":"a.rs","old":"x","new":"y"}"#, false, "ok");
            if cycle < 3 {
                assert_eq!(a1, LoopAction::Continue);
            }
            let a2 = guard.record("shell", r#"{"command":"cargo test"}"#, true, "test failed");
            match cycle {
                1 | 2 => assert_eq!(a2, LoopAction::Continue),
                3 | 4 => assert!(matches!(a2, LoopAction::Warn(msg) if msg.contains("edit → shell"))),
                5 => assert!(matches!(a2, LoopAction::Break(msg) if msg.contains("edit → shell"))),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn loop_guard_detects_period_3_cycle_and_ignores_progressing_cycles() {
        let mut guard = LoopGuard::new();
        // Progressing outputs must NOT warn.
        for cycle in 1..=5 {
            assert_eq!(
                guard.record("read_file", r#"{"path":"a.rs"}"#, false, &format!("v{cycle}")),
                LoopAction::Continue
            );
            assert_eq!(
                guard.record("edit", r#"{"file":"a.rs"}"#, false, &format!("diff {cycle}")),
                LoopAction::Continue
            );
            assert_eq!(
                guard.record("shell", r#"{"command":"cargo test"}"#, false, &format!("pass {cycle}")),
                LoopAction::Continue
            );
        }

        // Stagnant 3-step cycle warns at 3 and breaks at 5.
        let mut guard = LoopGuard::new();
        for cycle in 1..=5 {
            let _ = guard.record("read_file", r#"{"path":"a.rs"}"#, false, "same");
            let _ = guard.record("edit", r#"{"file":"a.rs"}"#, false, "same diff");
            let a3 = guard.record("shell", r#"{"command":"cargo test"}"#, true, "still failing");
            match cycle {
                1 | 2 => assert_eq!(a3, LoopAction::Continue),
                3 | 4 => assert!(matches!(a3, LoopAction::Warn(msg) if msg.contains("3-step"))),
                5 => assert!(matches!(a3, LoopAction::Break(msg) if msg.contains("read_file → edit → shell"))),
                _ => unreachable!(),
            }
        }
    }
}
