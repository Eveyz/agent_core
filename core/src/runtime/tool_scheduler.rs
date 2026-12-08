//! DAG-based tool scheduler.
//!
//! When the model emits multiple tool calls in one turn, we don't blindly run
//! them all in parallel (they may mutate the same file / depend on each other's
//! side effects), nor strictly sequentially (slow when they're independent).
//! Instead we build a small dependency graph keyed on the *resources* each call
//! touches and run the schedule topologically: independent calls run
//! concurrently on a `JoinSet`, dependent calls run in order.
//!
//! Rules:
//! - Two calls conflict if both *mutate* the same resource (write the same path,
//!   run a shell command, …). Reads never conflict with anything, so a batch of
//!   `read_file` / `grep` calls always parallelizes.
//! - Ties are broken by call order, so the schedule is deterministic for a given
//!   batch — important for reproducible traces.
//! - `ToolExecutionMode::Sequential` collapses the whole batch into a single
//!   chain (one node per index, each depending on the previous).

use serde_json::Value;

use crate::types::ToolExecutionMode;

/// One node in the execution graph — an already-approved tool call ready to run.
#[derive(Debug, Clone)]
pub(crate) struct SchedNode {
    /// Original index into the `allowed` / results vectors.
    pub idx: usize,
    pub tool_name: String,
    pub tool_call_id: String,
    pub args: Value,
    /// Resources this call *mutates* (writes/shell/network-POST-ish). Two calls
    /// sharing a mutable resource form an edge.
    pub mutations: Vec<ResourceKey>,
    /// Resources this call only *reads*. Reads never create edges.
    pub reads: Vec<ResourceKey>,
    /// When true (e.g. a tool overriding `execution_mode() == Sequential` like `repl`),
    /// this node acts as an ordering barrier against all preceding and succeeding nodes
    /// without forcing unrelated read-only nodes before/after it to serialize.
    pub sequential_barrier: bool,
}

/// A normalized handle on something a tool touches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ResourceKey {
    /// A filesystem path the tool reads or writes.
    Path(String),
    /// A directory prefix searched by tools like `grep` or `glob`.
    DirPrefix(String),
    /// A shell command — coarse-grained by the leading program (or `"(compound)"`).
    /// Conflicts with filesystem `Path`/`DirPrefix` resources so shell commands
    /// never race with file reads or edits.
    BashProgram(String),
    /// A network host.
    Host(String),
}

/// Edge list: `deps[i]` = the set of node indices that must finish before `i`.
#[derive(Debug, Default)]
pub(crate) struct DepGraph {
    /// `dependents[a]` contains `b` means "b waits on a".
    pub dependents: Vec<Vec<usize>>,
    /// `indegree[i]` = number of unfinished predecessors of `i`.
    pub indegree: Vec<usize>,
}

impl DepGraph {
    /// Build a dependency graph for `nodes` honoring `mode`.
    pub fn build(nodes: &[SchedNode], mode: ToolExecutionMode) -> Self {
        let n = nodes.len();
        let mut g = Self {
            dependents: vec![Vec::new(); n],
            indegree: vec![0; n],
        };

        if mode == ToolExecutionMode::Sequential {
            // Linear chain by index.
            for i in 1..n {
                g.dependents[i - 1].push(i);
                g.indegree[i] = 1;
            }
            return g;
        }

        // Parallel mode: add an edge a -> b (b waits on a, a < b) whenever b
        // mutates a resource that a *also* mutates (write-after-write / the
        // canonical hazardous case). Mutate-after-read is allowed to parallelize
        // since reads return a snapshot and don't affect the mutation.
        //
        // Index-order tiebreak keeps the graph a DAG by construction (edges only
        // go forward), so there is no cycle to detect here.
        for b in 1..n {
            for a in 0..b {
                if nodes[a].sequential_barrier
                    || nodes[b].sequential_barrier
                    || shares_mutable_resource(&nodes[a], &nodes[b])
                {
                    g.dependents[a].push(b);
                    g.indegree[b] += 1;
                }
            }
        }

        g
    }
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() || prefix == "/" {
        return true;
    }
    if path.starts_with(prefix) {
        return true;
    }
    path == prefix.trim_end_matches('/')
}

fn resources_conflict(a: &ResourceKey, b: &ResourceKey) -> bool {
    match (a, b) {
        (ResourceKey::Path(p1), ResourceKey::Path(p2)) => p1 == p2,
        (ResourceKey::Path(path), ResourceKey::DirPrefix(prefix))
        | (ResourceKey::DirPrefix(prefix), ResourceKey::Path(path)) => {
            path_matches_prefix(path, prefix)
        }
        (ResourceKey::DirPrefix(p1), ResourceKey::DirPrefix(p2)) => {
            path_matches_prefix(p1.trim_end_matches('/'), p2)
                || path_matches_prefix(p2.trim_end_matches('/'), p1)
        }
        // Shell commands and skill scripts can read/mutate arbitrary workspace files.
        (ResourceKey::BashProgram(_), ResourceKey::Path(_) | ResourceKey::DirPrefix(_))
        | (ResourceKey::Path(_) | ResourceKey::DirPrefix(_), ResourceKey::BashProgram(_)) => true,
        (ResourceKey::BashProgram(p1), ResourceKey::BashProgram(p2)) => {
            p1 == "(compound)"
                || p2 == "(compound)"
                || p1 == "(shell)"
                || p2 == "(shell)"
                || p1 == p2
        }
        (ResourceKey::Host(h1), ResourceKey::Host(h2)) => h1 == h2,
        _ => false,
    }
}

fn shares_mutable_resource(a: &SchedNode, b: &SchedNode) -> bool {
    // A mutation on either side conflicts with a mutation or read on the other
    // side for overlapping resources. Pure read/read never conflicts.
    for ma in &a.mutations {
        if b.mutations.iter().any(|mb| resources_conflict(ma, mb))
            || b.reads.iter().any(|rb| resources_conflict(ma, rb))
        {
            return true;
        }
    }
    for mb in &b.mutations {
        if a.reads.iter().any(|ra| resources_conflict(mb, ra)) {
            return true;
        }
    }
    false
}

/// Extract the resources a tool call touches from its parsed args.
///
/// `args` is the (possibly hook-rewritten) JSON arguments for the call. We only
/// look at well-known field names here; unknown tools default to no declared
/// resources, which means they're free to run in parallel — they're expected to
/// be effect-free relative to the local filesystem (e.g. pure compute / network
/// GET). Tools with side effects should expose them via these fields.
#[allow(dead_code)]
pub(crate) fn classify_resources(
    tool_name: &str,
    args: &Value,
) -> (Vec<ResourceKey>, Vec<ResourceKey>) {
    classify_resources_in_dir(tool_name, args, None)
}

/// Like [`classify_resources`], normalizing relative paths against `working_dir`
/// so relative and absolute paths targeting the same file resolve identically.
pub(crate) fn classify_resources_in_dir(
    tool_name: &str,
    args: &Value,
    working_dir: Option<&str>,
) -> (Vec<ResourceKey>, Vec<ResourceKey>) {
    let mut mutations = Vec::new();
    let mut reads = Vec::new();

    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str());
    let command = args.get("command").and_then(|v| v.as_str());
    let host = args
        .get("url")
        .or_else(|| args.get("host"))
        .and_then(|v| v.as_str());

    match tool_name {
        // File mutators.
        "write_file" | "edit" => {
            if let Some(p) = path {
                mutations.push(ResourceKey::Path(normalize_path_in_dir(p, working_dir)));
            }
        }
        // File readers.
        "read_file" => {
            if let Some(p) = path {
                reads.push(ResourceKey::Path(normalize_path_in_dir(p, working_dir)));
            }
        }
        // Search tools read the whole tree (coarse-grained: directory prefix).
        // They conflict with writes anywhere under that directory.
        "grep" | "glob" => {
            if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
                let norm = normalize_path_in_dir(p, working_dir);
                let prefix = if norm == "/" || norm.is_empty() {
                    norm
                } else {
                    format!("{norm}/")
                };
                reads.push(ResourceKey::DirPrefix(prefix));
            } else if let Some(wd) = working_dir {
                let norm = normalize_path(wd);
                let prefix = if norm == "/" || norm.is_empty() {
                    norm
                } else {
                    format!("{norm}/")
                };
                reads.push(ResourceKey::DirPrefix(prefix));
            } else {
                reads.push(ResourceKey::DirPrefix("/".to_string()));
            }
        }
        // Bash: pure read-only inspection commands (no redirects/subshells/compounds)
        // are classified as DirPrefix reads so they parallelize safely with `read_file`,
        // `grep`, and `glob` while still serializing with `write_file`/`edit`/mutating shells.
        "shell" | "bash" => {
            if let Some(cmd) = command {
                if is_pure_readonly_shell(cmd) {
                    let prefix = dir_prefix_for_working_dir(working_dir);
                    reads.push(ResourceKey::DirPrefix(prefix));
                } else {
                    mutations.push(ResourceKey::BashProgram(leading_program(cmd)));
                }
            } else {
                mutations.push(ResourceKey::BashProgram("(shell)".to_string()));
            }
        }
        // Network tools: keyed by host. GET is a read, everything else mutates.
        "webfetch" | "tavily_search" => {
            if let Some(h) = host {
                reads.push(ResourceKey::Host(host_of(h)));
            }
        }
        // git_* mutate the repo.
        "git_commit" => {
            let git_path = working_dir
                .map(|wd| normalize_path_in_dir(".git", Some(wd)))
                .unwrap_or_else(|| "/.git".to_string());
            mutations.push(ResourceKey::Path(git_path));
        }
        "git_status" | "git_diff" | "git_log" | "git_show" => {
            let git_path = working_dir
                .map(|wd| normalize_path_in_dir(".git", Some(wd)))
                .unwrap_or_else(|| "/.git".to_string());
            reads.push(ResourceKey::Path(git_path));
        }
        "skill_run_script" => {
            // Skill scripts execute arbitrary programs. Serialize per script
            // and conflict with filesystem/shell operations.
            let skill = args.get("skill").and_then(|v| v.as_str()).unwrap_or("*");
            let script = args.get("script").and_then(|v| v.as_str()).unwrap_or("*");
            mutations.push(ResourceKey::BashProgram(format!(
                "skill_run_script:{skill}:{script}"
            )));
        }
        name if crate::tools::script::is_skill_script_tool_name(name) => {
            // Legacy dynamic skill script tools execute arbitrary programs.
            mutations.push(ResourceKey::BashProgram(name.to_string()));
        }
        _ => {
            // Unknown tool: don't declare resources → free to parallelize.
            // If it had a path field, treat it conservatively as a mutation so
            // we never run two path-bearing unknown tools concurrently on the
            // same file.
            if let Some(p) = path {
                mutations.push(ResourceKey::Path(normalize_path_in_dir(p, working_dir)));
            }
        }
    }

    (mutations, reads)
}

fn is_absolute_path(p: &str) -> bool {
    p.starts_with('/') || std::path::Path::new(p).is_absolute()
}

fn normalize_path_in_dir(p: &str, working_dir: Option<&str>) -> String {
    if is_absolute_path(p) {
        normalize_path(p)
    } else if let Some(wd) = working_dir
        && !wd.is_empty()
    {
        normalize_path(&format!("{wd}/{p}"))
    } else {
        normalize_path(p)
    }
}

/// Collapse `.` / `..` and repeated slashes so that `./a/b` and `a/b` hash equal.
/// Preserves a leading `/` for absolute paths.
fn normalize_path(p: &str) -> String {
    let normalized_seps = p.replace('\\', "/");
    let leading_slash = normalized_seps.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in normalized_seps.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if leading_slash {
        if joined.is_empty() {
            "/".to_string()
        } else {
            format!("/{joined}")
        }
    } else {
        joined
    }
}

/// First token of a shell command, or `"(compound)"` when operators like `&&`,
/// `||`, `;`, or `|` appear so compound commands serialize with other shells.
fn leading_program(cmd: &str) -> String {
    if cmd.contains("&&") || cmd.contains("||") || cmd.contains(';') || cmd.contains('|') {
        return "(compound)".to_string();
    }
    let trimmed = cmd.trim_start();
    let first = trimmed.split_whitespace().next().unwrap_or("");
    // Strip a leading path: use just the basename (`/usr/bin/git` -> `git`).
    first.rsplit('/').next().unwrap_or(first).to_string()
}

fn dir_prefix_for_working_dir(working_dir: Option<&str>) -> String {
    if let Some(wd) = working_dir
        && !wd.is_empty()
    {
        let norm = normalize_path(wd);
        if norm == "/" || norm.is_empty() {
            norm
        } else {
            format!("{norm}/")
        }
    } else {
        "/".to_string()
    }
}

/// True only for simple, non-compound read-only shell commands with no redirection
/// or subshell substitution. Conservatively excludes `git` and anything with
/// shell metacharacters (`>`, `<`, `|`, `;`, `&`, `$`, `` ` ``).
fn is_pure_readonly_shell(cmd: &str) -> bool {
    if cmd.contains("&&")
        || cmd.contains("||")
        || cmd.contains(';')
        || cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('$')
        || cmd.contains('`')
        || cmd.contains('\n')
    {
        return false;
    }
    let trimmed = cmd.trim();
    let first = trimmed.split_whitespace().next().unwrap_or("");
    let prog = first.rsplit('/').next().unwrap_or(first);
    matches!(
        prog,
        "ls" | "pwd"
            | "cat"
            | "head"
            | "tail"
            | "wc"
            | "rg"
            | "grep"
            | "stat"
            | "file"
            | "which"
            | "tree"
            | "bat"
            | "du"
            | "df"
    )
}

/// Extract the hostname from a URL-ish string.
fn host_of(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_reads_parallelize() {
        let nodes = vec![
            SchedNode {
                idx: 0,
                tool_name: "read_file".into(),
                tool_call_id: "0".into(),
                args: serde_json::json!({"path": "a.rs"}),
                mutations: vec![],
                reads: vec![ResourceKey::Path("a.rs".into())],
                sequential_barrier: false,
            },
            SchedNode {
                idx: 1,
                tool_name: "read_file".into(),
                tool_call_id: "1".into(),
                args: serde_json::json!({"path": "b.rs"}),
                mutations: vec![],
                reads: vec![ResourceKey::Path("b.rs".into())],
                sequential_barrier: false,
            },
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 0], "two reads of different files");
    }

    #[test]
    fn write_after_read_of_same_file_serializes() {
        let nodes = vec![
            SchedNode {
                idx: 0,
                tool_name: "write_file".into(),
                tool_call_id: "0".into(),
                args: serde_json::json!({"path": "a.rs"}),
                mutations: vec![ResourceKey::Path("a.rs".into())],
                reads: vec![],
                sequential_barrier: false,
            },
            SchedNode {
                idx: 1,
                tool_name: "read_file".into(),
                tool_call_id: "1".into(),
                args: serde_json::json!({"path": "a.rs"}),
                mutations: vec![],
                reads: vec![ResourceKey::Path("a.rs".into())],
                sequential_barrier: false,
            },
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 1]);
        assert_eq!(g.dependents[0], vec![1]);
    }

    #[test]
    fn sequential_mode_full_chain() {
        let nodes: Vec<_> = (0..3)
            .map(|i| SchedNode {
                idx: i,
                tool_name: "read_file".into(),
                tool_call_id: i.to_string(),
                args: serde_json::json!({"path": format!("f{i}")}),
                mutations: vec![],
                reads: vec![ResourceKey::Path(format!("f{i}"))],
                sequential_barrier: false,
            })
            .collect();
        let g = DepGraph::build(&nodes, ToolExecutionMode::Sequential);
        assert_eq!(g.indegree, vec![0, 1, 1]);
    }

    #[test]
    fn classify_writes_and_reads() {
        let (mut_w, _) = classify_resources("write_file", &serde_json::json!({"path": "./x/y.rs"}));
        assert_eq!(mut_w, vec![ResourceKey::Path("x/y.rs".into())]);

        let (_, reads) = classify_resources("read_file", &serde_json::json!({"path": "x/y.rs"}));
        assert_eq!(reads, vec![ResourceKey::Path("x/y.rs".into())]);

        let (mut_b, _) = classify_resources(
            "shell",
            &serde_json::json!({"command": "/usr/bin/git status"}),
        );
        assert_eq!(mut_b, vec![ResourceKey::BashProgram("git".into())]);
    }

    #[test]
    fn skill_scripts_are_classified_as_mutations() {
        let (mutations, reads) =
            classify_resources("skill.reporting.export", &serde_json::json!({}));
        assert!(reads.is_empty());
        assert_eq!(
            mutations,
            vec![ResourceKey::BashProgram(
                "skill.reporting.export".to_string()
            )]
        );
        let (sanitized, _) = classify_resources("skill_reporting_export", &serde_json::json!({}));
        assert_eq!(
            sanitized,
            vec![ResourceKey::BashProgram(
                "skill_reporting_export".to_string()
            )]
        );
    }

    fn make_node(idx: usize, tool_name: &str, args: Value, working_dir: Option<&str>) -> SchedNode {
        let (mutations, reads) = classify_resources_in_dir(tool_name, &args, working_dir);
        SchedNode {
            idx,
            tool_name: tool_name.into(),
            tool_call_id: idx.to_string(),
            args,
            mutations,
            reads,
            sequential_barrier: false,
        }
    }

    #[test]
    fn edit_and_shell_serialize_in_parallel_mode() {
        let nodes = vec![
            make_node(0, "edit", serde_json::json!({"path": "src/lib.rs"}), None),
            make_node(1, "shell", serde_json::json!({"command": "cargo test"}), None),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 1]);
        assert_eq!(g.dependents[0], vec![1]);
    }

    #[test]
    fn write_file_and_grep_prefix_serialize() {
        let nodes = vec![
            make_node(
                0,
                "write_file",
                serde_json::json!({"path": "src/a.rs"}),
                None,
            ),
            make_node(
                1,
                "grep",
                serde_json::json!({"pattern": "foo", "path": "src"}),
                None,
            ),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 1]);
        assert_eq!(g.dependents[0], vec![1]);

        // Sibling directory with shared string prefix must not false-conflict.
        let disjoint = vec![
            make_node(
                0,
                "write_file",
                serde_json::json!({"path": "src_extra/a.rs"}),
                None,
            ),
            make_node(
                1,
                "grep",
                serde_json::json!({"pattern": "foo", "path": "src"}),
                None,
            ),
        ];
        let g_disjoint = DepGraph::build(&disjoint, ToolExecutionMode::Parallel);
        assert_eq!(g_disjoint.indegree, vec![0, 0]);
    }

    #[test]
    fn read_files_and_grep_stay_parallel() {
        let nodes = vec![
            make_node(0, "read_file", serde_json::json!({"path": "a.rs"}), None),
            make_node(1, "read_file", serde_json::json!({"path": "b.rs"}), None),
            make_node(
                2,
                "grep",
                serde_json::json!({"pattern": "foo", "path": "src"}),
                None,
            ),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 0, 0]);
    }

    #[test]
    fn relative_and_absolute_paths_collide_under_working_dir() {
        let nodes = vec![
            make_node(
                0,
                "write_file",
                serde_json::json!({"path": "src/lib.rs"}),
                Some("/repo"),
            ),
            make_node(
                1,
                "read_file",
                serde_json::json!({"path": "/repo/src/lib.rs"}),
                Some("/repo"),
            ),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 1]);
    }

    #[test]
    fn compound_shell_commands_serialize_with_other_shells() {
        let (mutations, _) = classify_resources(
            "shell",
            &serde_json::json!({"command": "cd sub && cargo test"}),
        );
        assert_eq!(mutations, vec![ResourceKey::BashProgram("(compound)".into())]);

        let nodes = vec![
            make_node(
                0,
                "shell",
                serde_json::json!({"command": "cd sub && cargo test"}),
                None,
            ),
            make_node(1, "shell", serde_json::json!({"command": "ls"}), None),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        assert_eq!(g.indegree, vec![0, 1]);
    }

    #[test]
    fn sequential_barrier_preserves_parallelism_of_surrounding_reads() {
        let mut repl_node = make_node(2, "repl", serde_json::json!({"language": "python", "code": "1+1"}), None);
        repl_node.sequential_barrier = true;

        let nodes = vec![
            make_node(0, "read_file", serde_json::json!({"path": "a.rs"}), None),
            make_node(1, "read_file", serde_json::json!({"path": "b.rs"}), None),
            repl_node,
            make_node(3, "read_file", serde_json::json!({"path": "c.rs"}), None),
            make_node(4, "read_file", serde_json::json!({"path": "d.rs"}), None),
        ];
        let g = DepGraph::build(&nodes, ToolExecutionMode::Parallel);
        // Reads 0 and 1 run in parallel; repl (2) waits on both 0 and 1; reads 3 and 4
        // each wait only on repl (2), so 3 and 4 run in parallel once repl finishes.
        assert_eq!(g.indegree, vec![0, 0, 2, 1, 1]);
        assert_eq!(g.dependents[2], vec![3, 4]);
    }

    #[test]
    fn readonly_shell_parallelizes_with_reads_but_serializes_with_writes() {
        let parallel_nodes = vec![
            make_node(0, "read_file", serde_json::json!({"path": "src/lib.rs"}), Some("/repo")),
            make_node(1, "shell", serde_json::json!({"command": "ls -la src"}), Some("/repo")),
        ];
        assert_eq!(
            DepGraph::build(&parallel_nodes, ToolExecutionMode::Parallel).indegree,
            vec![0, 0]
        );

        let write_then_ls = vec![
            make_node(0, "write_file", serde_json::json!({"path": "src/lib.rs"}), Some("/repo")),
            make_node(1, "shell", serde_json::json!({"command": "ls -la src"}), Some("/repo")),
        ];
        assert_eq!(
            DepGraph::build(&write_then_ls, ToolExecutionMode::Parallel).indegree,
            vec![0, 1]
        );

        // Redirect turns `ls` into a mutation -> must serialize with reads.
        let redirect_shell = vec![
            make_node(0, "shell", serde_json::json!({"command": "ls > out.txt"}), Some("/repo")),
            make_node(1, "read_file", serde_json::json!({"path": "out.txt"}), Some("/repo")),
        ];
        assert_eq!(
            DepGraph::build(&redirect_shell, ToolExecutionMode::Parallel).indegree,
            vec![0, 1]
        );
    }
}
