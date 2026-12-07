//! Deterministic session file touch ledger (PLAN-0016).
//!
//! Updated from successful tool calls (`read_file` / `write_file` / `edit`).
//! Injected into RollingSummary on compact — the LLM must not invent paths.

use std::collections::HashSet;
use std::path::Path;

/// Cap on paths kept across all buckets combined (approx).
pub const FILE_LEDGER_CAP: usize = 40;

/// Paths touched during a Run, classified by operation.
#[derive(Debug, Clone, Default)]
pub struct FileLedger {
    pub read: Vec<String>,
    pub wrote: Vec<String>,
    pub deleted: Vec<String>,
}

impl FileLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_read(&mut self, path: impl AsRef<Path>) {
        let p = normalize(path);
        if p.is_empty() {
            return;
        }
        // wrote dominates — keep in wrote, don't also list as read-only.
        if self.wrote.iter().any(|w| w == &p) {
            return;
        }
        push_unique_capped(&mut self.read, p, FILE_LEDGER_CAP);
        self.trim_total();
    }

    pub fn record_wrote(&mut self, path: impl AsRef<Path>) {
        let p = normalize(path);
        if p.is_empty() {
            return;
        }
        self.read.retain(|r| r != &p);
        push_unique_capped(&mut self.wrote, p, FILE_LEDGER_CAP);
        self.trim_total();
    }

    pub fn record_deleted(&mut self, path: impl AsRef<Path>) {
        let p = normalize(path);
        if p.is_empty() {
            return;
        }
        self.read.retain(|r| r != &p);
        self.wrote.retain(|w| w != &p);
        push_unique_capped(&mut self.deleted, p, FILE_LEDGER_CAP);
        self.trim_total();
    }

    /// Update from a successful tool call's name + JSON arguments.
    /// Guards on tool name BEFORE parsing JSON so non-file tools pay zero parse cost.
    pub fn observe_tool(&mut self, name: &str, arguments: &str) {
        match name {
            "read_file" => {
                if let Some(p) = extract_path_arg(arguments) {
                    self.record_read(p);
                }
            }
            "write_file" | "edit" => {
                if let Some(p) = extract_path_arg(arguments) {
                    self.record_wrote(p);
                }
            }
            _ => {}
        }
    }

    fn trim_total(&mut self) {
        let total = self.read.len() + self.wrote.len() + self.deleted.len();
        if total <= FILE_LEDGER_CAP {
            return;
        }
        // Drop oldest reads first, then oldest writes, then deletes.
        let mut excess = total - FILE_LEDGER_CAP;
        while excess > 0 && !self.read.is_empty() {
            self.read.remove(0);
            excess -= 1;
        }
        while excess > 0 && !self.wrote.is_empty() {
            self.wrote.remove(0);
            excess -= 1;
        }
        while excess > 0 && !self.deleted.is_empty() {
            self.deleted.remove(0);
            excess -= 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.wrote.is_empty() && self.deleted.is_empty()
    }

    /// Seed the ledger from an existing model window (prior `[RollingSummary]`
    /// plus successful `read_file`/`write_file`/`edit` tool calls from earlier
    /// Runs in the same session) so file-touch history survives across Runs.
    pub fn seed_from_messages(&mut self, messages: &[crate::types::Message]) {
        if let Some(summary) = crate::compressor::find_rolling_summary(messages) {
            for p in &summary.files.read {
                self.record_read(p);
            }
            for p in &summary.files.wrote {
                self.record_wrote(p);
            }
            for p in &summary.files.deleted {
                self.record_deleted(p);
            }
        }

        let failed_ids: HashSet<&str> = messages
            .iter()
            .filter(|m| m.role == crate::types::Role::Tool)
            .filter(|m| {
                m.content
                    .as_deref()
                    .is_some_and(crate::runtime::execution::tool_result_is_error)
            })
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();

        for msg in messages {
            if msg.role != crate::types::Role::Assistant {
                continue;
            }
            if let Some(ref calls) = msg.tool_calls {
                for tc in calls {
                    if failed_ids.contains(tc.id.as_str()) {
                        continue;
                    }
                    self.observe_tool(&tc.function.name, &tc.function.arguments);
                }
            }
        }
    }
}

fn normalize(path: impl AsRef<Path>) -> String {
    path.as_ref().to_string_lossy().trim().to_string()
}

fn push_unique_capped(list: &mut Vec<String>, path: String, cap: usize) {
    if let Some(pos) = list.iter().position(|p| p == &path) {
        list.remove(pos);
    }
    list.push(path);
    while list.len() > cap {
        list.remove(0);
    }
}

fn extract_path_arg(arguments: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(arguments).ok()?;
    v.get("file_path")
        .or_else(|| v.get("path"))
        .and_then(|p| p.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Merge two path lists with uniqueness, preferring order of `a` then new from `b`.
pub fn merge_path_lists(a: &[String], b: &[String], cap: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in a.iter().chain(b.iter()) {
        if seen.insert(p.clone()) {
            out.push(p.clone());
        }
    }
    while out.len() > cap {
        out.remove(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrote_dominates_read() {
        let mut led = FileLedger::new();
        led.record_read("src/a.rs");
        led.record_wrote("src/a.rs");
        assert!(led.read.is_empty());
        assert_eq!(led.wrote, vec!["src/a.rs".to_string()]);
    }

    #[test]
    fn observe_tools() {
        let mut led = FileLedger::new();
        led.observe_tool("read_file", r#"{"path":"/tmp/x.rs","offset":1}"#);
        led.observe_tool(
            "edit",
            r#"{"file_path":"/tmp/x.rs","old_string":"a","new_string":"b"}"#,
        );
        assert!(led.read.is_empty());
        assert_eq!(led.wrote, vec!["/tmp/x.rs".to_string()]);
    }

    #[test]
    fn cap_trims_oldest_reads() {
        let mut led = FileLedger::new();
        for i in 0..50 {
            led.record_read(format!("f{i}.rs"));
        }
        assert!(led.read.len() <= FILE_LEDGER_CAP);
        assert!(!led.read.iter().any(|p| p == "f0.rs"));
    }

    #[test]
    fn seed_from_messages_inherits_rolling_summary_and_successful_tool_calls() {
        use crate::compressor::{SummaryFiles, TurnSummary};
        use crate::types::{FunctionCall, Message, ToolCall};

        let prior = TurnSummary {
            files: SummaryFiles {
                read: vec!["docs/arch.md".into()],
                wrote: vec!["src/old.rs".into()],
                deleted: vec!["src/dead.rs".into()],
            },
            ..Default::default()
        };
        let msgs = vec![
            Message::user(&prior.to_message_content()),
            Message::assistant_with_tools(
                "",
                vec![
                    ToolCall {
                        id: "c1".into(),
                        call_type: "function".into(),
                        function: FunctionCall {
                            name: "read_file".into(),
                            arguments: r#"{"path":"src/lib.rs"}"#.into(),
                        },
                    },
                    ToolCall {
                        id: "c2".into(),
                        call_type: "function".into(),
                        function: FunctionCall {
                            name: "edit".into(),
                            arguments: r#"{"file_path":"src/lib.rs"}"#.into(),
                        },
                    },
                    ToolCall {
                        id: "c3".into(),
                        call_type: "function".into(),
                        function: FunctionCall {
                            name: "write_file".into(),
                            arguments: r#"{"path":"src/failed.rs"}"#.into(),
                        },
                    },
                ],
            ),
            Message::tool("c1".into(), "ok".into(), Some("read_file".into())),
            Message::tool("c2".into(), "edited".into(), Some("edit".into())),
            Message::tool(
                "c3".into(),
                "Error: permission denied".into(),
                Some("write_file".into()),
            ),
        ];

        let mut led = FileLedger::new();
        led.seed_from_messages(&msgs);
        assert!(led.read.contains(&"docs/arch.md".to_string()));
        assert!(!led.read.contains(&"src/lib.rs".to_string()));
        assert!(led.wrote.contains(&"src/old.rs".to_string()));
        assert!(led.wrote.contains(&"src/lib.rs".to_string()));
        assert!(led.deleted.contains(&"src/dead.rs".to_string()));
        assert!(!led.wrote.contains(&"src/failed.rs".to_string()));
    }
}
