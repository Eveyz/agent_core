use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::model::{
    BranchGuard, FailurePolicy, NodeKey, NodeKind, NodeMetrics, NodeSnapshot, NodeStatus,
    RunSnapshot, RunStatus, StoredRun, ValueExpr, WorkflowEvent, WorkflowEventKind, WorkflowSpec,
};

pub fn validate_spec(spec: &WorkflowSpec) -> Result<()> {
    if spec.schema_version != 1 {
        bail!(
            "unsupported workflow schema version: {}",
            spec.schema_version
        );
    }
    if spec.nodes.is_empty() {
        bail!("workflow must contain at least one node");
    }

    let keys: HashSet<_> = spec.nodes.iter().map(|node| node.key.clone()).collect();
    if keys.len() != spec.nodes.len() {
        bail!("workflow node keys must be unique");
    }

    for node in &spec.nodes {
        for dependency in &node.after {
            if !keys.contains(dependency) {
                bail!(
                    "workflow node '{}' depends on missing node '{}'",
                    node.key.0,
                    dependency.0
                );
            }
        }
        if let Some(guard) = &node.when {
            if !keys.contains(&guard.router) {
                bail!(
                    "workflow node '{}' branch guard references missing router '{}'",
                    node.key.0,
                    guard.router.0
                );
            }
            if !node.after.contains(&guard.router) {
                bail!(
                    "workflow node '{}' branch guard references router '{}' without declaring it in after",
                    node.key.0,
                    guard.router.0
                );
            }
        }
        if let NodeKind::Loop {
            body,
            max_iterations,
            ..
        } = &node.kind
        {
            if *max_iterations == 0 {
                bail!(
                    "loop node '{}' max_iterations must be greater than zero",
                    node.key.0
                );
            }
            validate_spec(body)?;
        }
        for expression in node.inputs.values() {
            validate_value_expr(expression, &keys, Some((&node.key, &node.after)))?;
        }
    }
    validate_value_expr(&spec.result, &keys, None)?;

    let mut indegree: BTreeMap<NodeKey, usize> = spec
        .nodes
        .iter()
        .map(|node| (node.key.clone(), 0))
        .collect();
    let mut outgoing: BTreeMap<NodeKey, Vec<NodeKey>> = BTreeMap::new();
    for node in &spec.nodes {
        for dependency in &node.after {
            *indegree
                .get_mut(&node.key)
                .ok_or_else(|| anyhow::anyhow!("missing node indegree"))? += 1;
            outgoing
                .entry(dependency.clone())
                .or_default()
                .push(node.key.clone());
        }
    }

    let mut queue: VecDeque<_> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(key, _)| key.clone())
        .collect();
    let mut visited = 0usize;
    while let Some(key) = queue.pop_front() {
        visited += 1;
        for target in outgoing.get(&key).into_iter().flatten() {
            let degree = indegree
                .get_mut(target)
                .ok_or_else(|| anyhow::anyhow!("missing target indegree"))?;
            *degree -= 1;
            if *degree == 0 {
                queue.push_back(target.clone());
            }
        }
    }
    if visited != spec.nodes.len() {
        bail!("workflow contains a cycle");
    }
    Ok(())
}

fn validate_value_expr(
    expression: &ValueExpr,
    keys: &HashSet<NodeKey>,
    consumer: Option<(&NodeKey, &[NodeKey])>,
) -> Result<()> {
    match expression {
        ValueExpr::NodeOutput { node, .. } => {
            if !keys.contains(node) {
                bail!("value expression references missing node '{}'", node.0);
            }
            if let Some((consumer, dependencies)) = consumer {
                if !dependencies.contains(node) {
                    bail!(
                        "node '{}' reads '{}' without declaring it in after",
                        consumer.0,
                        node.0
                    );
                }
            }
        }
        ValueExpr::Object { fields } => {
            for nested in fields.values() {
                validate_value_expr(nested, keys, consumer)?;
            }
        }
        ValueExpr::Array { items } => {
            for nested in items {
                validate_value_expr(nested, keys, consumer)?;
            }
        }
        ValueExpr::Literal { .. }
        | ValueExpr::RunInput { .. }
        | ValueExpr::StateKey { .. }
        | ValueExpr::Template { .. } => {}
    }
    Ok(())
}

fn seed_initial_state(input: &Value) -> BTreeMap<String, Value> {
    let mut state = BTreeMap::new();
    if !input.is_null() {
        state.insert("input".to_string(), input.clone());
        if let Value::Object(map) = input {
            for (k, v) in map {
                if k != "input" {
                    state.insert(k.clone(), v.clone());
                }
            }
        }
    }
    state
}

/// Extract the clean user-facing value from a node output (e.g. unwrapping
/// `agent.handoff@1` or `wait_signal` envelopes so downstream prompts and
/// shared Session State receive readable data instead of internal wrappers).
pub fn extract_readable_output(output: &Value) -> Value {
    if let Some(obj) = output.as_object() {
        if obj.get("schema").and_then(Value::as_str) == Some("agent.handoff@1") {
            if let Some(parsed) = obj.get("data").and_then(|d| d.get("parsed")) {
                if !parsed.is_null() {
                    return parsed.clone();
                }
            }
            if let Some(summary) = obj.get("summary") {
                return summary.clone();
            }
        }
        if obj.contains_key("signal") && obj.contains_key("payload") {
            if let Some(payload) = obj.get("payload") {
                return payload.clone();
            }
        }
        if obj.contains_key("selected") && obj.contains_key("output") {
            if let Some(inner) = obj.get("output") {
                return inner.clone();
            }
        }
    }
    output.clone()
}

pub fn extract_node_metrics(output: &Value) -> NodeMetrics {
    let Some(obj) = output.as_object() else {
        return NodeMetrics::default();
    };
    if let Some(metrics_val) = obj.get("metrics") {
        if let Ok(metrics) = serde_json::from_value::<NodeMetrics>(metrics_val.clone()) {
            return metrics;
        }
    }
    if let Some(data) = obj.get("data").and_then(Value::as_object) {
        return NodeMetrics {
            token_input: data.get("token_input").and_then(Value::as_u64).unwrap_or(0),
            token_output: data
                .get("token_output")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            latency_ms: data.get("latency_ms").and_then(Value::as_u64).unwrap_or(0),
            iterations: data.get("iterations").and_then(Value::as_u64).unwrap_or(0) as u32,
            model_used: data
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
    }
    NodeMetrics::default()
}

pub fn init_snapshot(run: &StoredRun) -> RunSnapshot {
    RunSnapshot {
        run_id: run.run_id.clone(),
        request_id: run.request_id.clone(),
        status: RunStatus::Pending,
        last_sequence: 0,
        nodes: run
            .manifest
            .program
            .nodes
            .iter()
            .map(|node| {
                (
                    node.key.clone(),
                    NodeSnapshot {
                        status: NodeStatus::Pending,
                        attempt: 0,
                        output: Value::Null,
                        artifacts: Vec::new(),
                        error: String::new(),
                        retryable: false,
                        metrics: NodeMetrics::default(),
                        waiting_signal: String::new(),
                        waiting_prompt: String::new(),
                    },
                )
            })
            .collect(),
        state: seed_initial_state(&run.input),
        output: Value::Null,
        error: String::new(),
    }
}

/// Incrementally apply a batch of new events onto an existing `RunSnapshot` in O(k) time.
/// When `node_index` is supplied, `NodeCompleted` output-key lookups are O(1) with zero
/// per-call allocations.
pub fn apply_events_with_index(
    run: &StoredRun,
    node_index: Option<&HashMap<NodeKey, usize>>,
    snapshot: &mut RunSnapshot,
    events: &[WorkflowEvent],
) -> Result<()> {
    let mut lazy_output_keys: Option<HashMap<&NodeKey, &str>> = None;

    for event in events {
        snapshot.last_sequence = event.sequence;
        match &event.kind {
            WorkflowEventKind::RunCreated => {}
            WorkflowEventKind::RunStarted => snapshot.status = RunStatus::Running,
            WorkflowEventKind::NodeScheduled { node, attempt, .. } => {
                let state = node_mut(snapshot, node)?;
                state.status = NodeStatus::Scheduled;
                state.attempt = *attempt;
                state.error.clear();
                state.waiting_signal.clear();
                state.waiting_prompt.clear();
            }
            WorkflowEventKind::AttemptStarted { node, .. } => {
                node_mut(snapshot, node)?.status = NodeStatus::Running;
            }
            WorkflowEventKind::NodeCompleted {
                node,
                output,
                artifacts,
            } => {
                let metrics = extract_node_metrics(output);
                let readable = extract_readable_output(output);
                {
                    let state = node_mut(snapshot, node)?;
                    state.status = NodeStatus::Succeeded;
                    state.output = output.clone();
                    state.artifacts = artifacts.clone();
                    state.metrics = metrics;
                    state.error.clear();
                    state.retryable = false;
                    state.waiting_signal.clear();
                    state.waiting_prompt.clear();
                }
                let output_key = if let Some(idx_map) = node_index {
                    idx_map
                        .get(node)
                        .map(|&idx| run.manifest.program.nodes[idx].output_key.as_str())
                } else {
                    let map = lazy_output_keys.get_or_insert_with(|| {
                        run.manifest
                            .program
                            .nodes
                            .iter()
                            .map(|n| (&n.key, n.output_key.as_str()))
                            .collect()
                    });
                    map.get(node).copied()
                };
                if let Some(output_key) = output_key {
                    if !output_key.trim().is_empty() {
                        snapshot.state.insert(output_key.to_string(), readable.clone());
                    }
                }
                snapshot.state.insert(node.0.clone(), readable);
            }
            WorkflowEventKind::NodeFailed {
                node,
                error,
                retryable,
            } => {
                let state = node_mut(snapshot, node)?;
                state.status = NodeStatus::Failed;
                state.error = error.clone();
                state.retryable = *retryable;
                state.waiting_signal.clear();
                state.waiting_prompt.clear();
            }
            WorkflowEventKind::NodeSkipped { node, reason } => {
                let state = node_mut(snapshot, node)?;
                state.status = NodeStatus::Skipped;
                if !reason.is_empty() {
                    state.error = reason.clone();
                }
                state.waiting_signal.clear();
                state.waiting_prompt.clear();
            }
            WorkflowEventKind::RetryScheduled { node, .. } => {
                node_mut(snapshot, node)?.status = NodeStatus::Pending;
            }
            WorkflowEventKind::NodeWaiting {
                node,
                signal,
                prompt,
            } => {
                let state = node_mut(snapshot, node)?;
                state.status = NodeStatus::Waiting;
                state.waiting_signal = signal.clone();
                state.waiting_prompt = prompt.clone();
            }
            WorkflowEventKind::TimerScheduled { .. } | WorkflowEventKind::TimerFired { .. } => {}
            WorkflowEventKind::NodeNeedsAttention { node, reason } => {
                let state = node_mut(snapshot, node)?;
                state.status = NodeStatus::NeedsAttention;
                state.error = reason.clone();
                snapshot.status = RunStatus::NeedsAttention;
                snapshot.error = reason.clone();
            }
            WorkflowEventKind::SignalReceived { .. } | WorkflowEventKind::SignalConsumed { .. } => {
            }
            WorkflowEventKind::RunPaused { .. } => snapshot.status = RunStatus::Paused,
            WorkflowEventKind::RunResumed { .. } => snapshot.status = RunStatus::Running,
            WorkflowEventKind::RunCompleted { output } => {
                snapshot.status = RunStatus::Succeeded;
                snapshot.output = output.clone();
            }
            WorkflowEventKind::RunFailed { error } => {
                snapshot.status = RunStatus::Failed;
                snapshot.error = error.clone();
            }
            WorkflowEventKind::RunCancelled { .. } => snapshot.status = RunStatus::Cancelled,
        }
    }
    if snapshot.status == RunStatus::Running
        && snapshot
            .nodes
            .values()
            .any(|node| node.status == NodeStatus::Waiting)
        && !snapshot
            .nodes
            .values()
            .any(|node| matches!(node.status, NodeStatus::Scheduled | NodeStatus::Running))
        && ready_nodes(&run.manifest.program, snapshot).is_empty()
        && skippable_nodes(&run.manifest.program, snapshot).is_empty()
    {
        snapshot.status = RunStatus::Waiting;
    }
    Ok(())
}

pub fn apply_events(
    run: &StoredRun,
    snapshot: &mut RunSnapshot,
    events: &[WorkflowEvent],
) -> Result<()> {
    apply_events_with_index(run, None, snapshot, events)
}

pub fn replay(run: &StoredRun, events: &[WorkflowEvent]) -> Result<RunSnapshot> {
    let mut snapshot = init_snapshot(run);
    apply_events(run, &mut snapshot, events)?;
    Ok(snapshot)
}

fn node_mut<'a>(snapshot: &'a mut RunSnapshot, node: &NodeKey) -> Result<&'a mut NodeSnapshot> {
    snapshot
        .nodes
        .get_mut(node)
        .ok_or_else(|| anyhow::anyhow!("event references missing workflow node: {}", node.0))
}

fn branch_selected(snapshot: &RunSnapshot, guard: &BranchGuard, node_key: &NodeKey) -> Option<bool> {
    let router_state = snapshot.nodes.get(&guard.router)?;
    match router_state.status {
        NodeStatus::Skipped => Some(false),
        NodeStatus::Succeeded => {
            let selected = router_state
                .output
                .get("selected")
                .and_then(Value::as_array);
            let Some(selected) = selected else {
                // Backward compatibility: if an upstream Choice node didn't emit a
                // `selected` list (legacy transform), allow downstream to run.
                return Some(true);
            };
            let matched = selected.iter().any(|item| {
                item.as_str().is_some_and(|val| {
                    val == guard.branch || val == node_key.0
                })
            });
            Some(matched)
        }
        _ => None,
    }
}

/// Pending nodes whose branch was not selected by an upstream Router or whose
/// entire set of upstream dependencies was skipped.
pub fn skippable_nodes(spec: &WorkflowSpec, snapshot: &RunSnapshot) -> Vec<(NodeKey, String)> {
    if snapshot.status != RunStatus::Running {
        return Vec::new();
    }
    let mut to_skip = Vec::new();
    for node in &spec.nodes {
        let Some(state) = snapshot.nodes.get(&node.key) else {
            continue;
        };
        if state.status != NodeStatus::Pending {
            continue;
        }
        if let Some(guard) = &node.when {
            if branch_selected(snapshot, guard, &node.key) == Some(false) {
                to_skip.push((
                    node.key.clone(),
                    format!("branch '{}' not selected by '{}'", guard.branch, guard.router.0),
                ));
                continue;
            }
        }
        if !node.after.is_empty()
            && node.after.iter().all(|dependency| {
                snapshot
                    .nodes
                    .get(dependency)
                    .is_some_and(|dep| dep.status == NodeStatus::Skipped)
            })
        {
            to_skip.push((
                node.key.clone(),
                "all upstream dependencies were skipped".to_string(),
            ));
        }
    }
    to_skip
}

pub fn ready_nodes(spec: &WorkflowSpec, snapshot: &RunSnapshot) -> Vec<NodeKey> {
    if snapshot.status != RunStatus::Running {
        return Vec::new();
    }
    spec.nodes
        .iter()
        .filter(|node| {
            let is_pending = snapshot
                .nodes
                .get(&node.key)
                .is_some_and(|state| state.status == NodeStatus::Pending);
            if !is_pending {
                return false;
            }
            if let Some(guard) = &node.when {
                if branch_selected(snapshot, guard, &node.key) != Some(true) {
                    return false;
                }
            }
            if node.after.is_empty() {
                return true;
            }
            let all_settled = node.after.iter().all(|dependency| {
                snapshot.nodes.get(dependency).is_some_and(|state| {
                    matches!(state.status, NodeStatus::Succeeded | NodeStatus::Skipped)
                        || (matches!(spec.policy.on_failure, FailurePolicy::Continue)
                            && state.status == NodeStatus::Failed)
                })
            });
            if !all_settled {
                return false;
            }
            // If every single dependency was skipped, `skippable_nodes` handles it.
            let any_active_dep = node.after.iter().any(|dependency| {
                snapshot
                    .nodes
                    .get(dependency)
                    .is_some_and(|state| state.status != NodeStatus::Skipped)
            });
            any_active_dep
        })
        .map(|node| node.key.clone())
        .collect()
}

pub fn resolve_value(expr: &ValueExpr, run: &StoredRun, snapshot: &RunSnapshot) -> Result<Value> {
    match expr {
        ValueExpr::Literal { value } => Ok(value.clone()),
        ValueExpr::RunInput { pointer } => resolve_pointer(&run.input, pointer),
        ValueExpr::NodeOutput { node, pointer } => {
            let output = snapshot
                .nodes
                .get(node)
                .ok_or_else(|| {
                    anyhow::anyhow!("value expression references missing node: {}", node.0)
                })?
                .output
                .clone();
            resolve_pointer(&output, pointer)
        }
        ValueExpr::StateKey { key, pointer } => {
            let value = snapshot
                .state
                .get(key)
                .cloned()
                .unwrap_or(Value::Null);
            if pointer.is_empty() {
                Ok(value)
            } else {
                resolve_pointer(&value, pointer)
            }
        }
        ValueExpr::Template { template } => Ok(Value::String(render_template(
            template, run, snapshot,
        ))),
        ValueExpr::Object { fields } => {
            let fields: Result<Map<String, Value>> = fields
                .iter()
                .map(|(key, value)| Ok((key.clone(), resolve_value(value, run, snapshot)?)))
                .collect();
            Ok(Value::Object(fields?))
        }
        ValueExpr::Array { items } => items
            .iter()
            .map(|item| resolve_value(item, run, snapshot))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
    }
}

/// Interpolate `{{var}}` and legacy `{node.output}` placeholders against
/// shared Session State (`snapshot.state`), workflow input (`run.input`),
/// and completed node outputs (`snapshot.nodes`).
pub fn render_template(template: &str, run: &StoredRun, snapshot: &RunSnapshot) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let token = after_open[..end].trim();
        if let Some(value) = lookup_template_token(token, run, snapshot) {
            rendered.push_str(&value_to_prompt_string(&value));
        }
        rest = &after_open[end + 2..];
    }
    rendered.push_str(rest);
    rendered
}

fn lookup_template_token(token: &str, run: &StoredRun, snapshot: &RunSnapshot) -> Option<Value> {
    if token.is_empty() {
        return None;
    }
    if token == "input" {
        if let Some(task) = run.input.get("task").and_then(Value::as_str) {
            if run.input.as_object().is_some_and(|obj| obj.len() == 1) {
                return Some(Value::String(task.to_string()));
            }
        }
        return Some(run.input.clone());
    }
    if let Some(path) = token.strip_prefix("input.") {
        return lookup_dotted_path(&run.input, path);
    }
    if let Some(path) = token.strip_prefix("state.") {
        return lookup_state_path(&snapshot.state, path);
    }
    if let Some(path) = token
        .strip_prefix("steps.")
        .or_else(|| token.strip_prefix("nodes."))
    {
        return lookup_node_path(snapshot, path);
    }
    // ADK shorthand: `{{output_key}}` or `{{output_key.field}}`
    if let Some(val) = lookup_state_path(&snapshot.state, token) {
        return Some(val);
    }
    if let Some(val) = lookup_dotted_path(&run.input, token) {
        return Some(val);
    }
    lookup_node_path(snapshot, token)
}

fn lookup_state_path(state: &BTreeMap<String, Value>, path: &str) -> Option<Value> {
    if let Some(direct) = state.get(path) {
        return Some(direct.clone());
    }
    let (head, tail) = path.split_once('.')?;
    let root = state.get(head)?;
    lookup_dotted_path(root, tail)
}

fn lookup_node_path(snapshot: &RunSnapshot, path: &str) -> Option<Value> {
    let (node_key, tail) = match path.split_once('.') {
        Some((head, tail)) => (head, Some(tail)),
        None => (path, None),
    };
    let node_state = snapshot.nodes.get(&NodeKey(node_key.to_string()))?;
    if node_state.status == NodeStatus::Skipped {
        return None;
    }
    let readable = extract_readable_output(&node_state.output);
    match tail {
        None | Some("output") | Some("summary") => Some(readable),
        Some("raw") => Some(node_state.output.clone()),
        Some(rest) => {
            let trimmed = rest.strip_prefix("output.").unwrap_or(rest);
            lookup_dotted_path(&readable, trimmed)
                .or_else(|| lookup_dotted_path(&node_state.output, trimmed))
        }
    }
}

pub fn lookup_dotted_path(value: &Value, path: &str) -> Option<Value> {
    let mut current = value;
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        match current {
            Value::Object(map) => current = map.get(segment)?,
            Value::Array(items) => {
                let index: usize = segment.parse().ok()?;
                current = items.get(index)?;
            }
            _ => return None,
        }
    }
    Some(current.clone())
}

fn value_to_prompt_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn resolve_pointer(value: &Value, pointer: &str) -> Result<Value> {
    if pointer.is_empty() {
        return Ok(value.clone());
    }
    value
        .pointer(pointer)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("JSON pointer not found: {pointer}"))
}
