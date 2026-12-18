use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use futures::{FutureExt, StreamExt, stream::FuturesUnordered};
use parking_lot::Mutex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{
    activity::{ActivityInvocation, ActivityOutcome, ActivityRegistry, RecoveryDisposition},
    model::{
        CommandReceipt, EffectPolicy, NodeKey, NodeKind, NodeMetrics, NodeSpec, NodeStatus,
        ObserveRun, ResourceClaim, RunId, RunManifest, RunObservation, RunSnapshot, RunStatus,
        StartReceipt, StartRun, StoredRun, WorkflowCommand, WorkflowEvent, WorkflowEventKind,
        WorkflowSource, WorkflowSpec,
    },
    reducer::{
        apply_events_with_index, extract_readable_output, init_snapshot, lookup_dotted_path,
        ready_nodes, replay, resolve_value, skippable_nodes, validate_spec,
    },
    store::{CreateStoredRun, WorkflowStore, is_history_conflict},
};

pub type WorkflowStateListener = Arc<dyn Fn(&RunSnapshot, &[WorkflowEvent]) + Send + Sync>;

#[async_trait]
pub trait WorkflowRuntime: Send + Sync {
    async fn start(&self, request: StartRun) -> Result<StartReceipt>;
    async fn command(&self, run_id: &RunId, command: WorkflowCommand) -> Result<CommandReceipt>;
    async fn observe(&self, query: ObserveRun) -> Result<RunObservation>;
    async fn recover(&self) -> Result<Vec<RunId>>;
}

const MAX_CACHED_TERMINAL_RUNS: usize = 32;

struct CachedRun {
    run: Arc<StoredRun>,
    snapshot: Arc<RunSnapshot>,
    history: Vec<WorkflowEvent>,
    node_index: HashMap<NodeKey, usize>,
}

impl CachedRun {
    fn from_loaded(run: StoredRun, history: Vec<WorkflowEvent>) -> Result<Self> {
        let snapshot = Arc::new(replay(&run, &history)?);
        let node_index = run
            .manifest
            .program
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.key.clone(), i))
            .collect();
        Ok(Self {
            run: Arc::new(run),
            snapshot,
            history,
            node_index,
        })
    }

    fn from_new(run: StoredRun) -> Self {
        let created_event = WorkflowEvent {
            run_id: run.run_id.clone(),
            sequence: 0,
            created_at: Utc::now().to_rfc3339(),
            kind: WorkflowEventKind::RunCreated,
        };
        let snapshot = Arc::new(init_snapshot(&run));
        let node_index = run
            .manifest
            .program
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.key.clone(), i))
            .collect();
        Self {
            run: Arc::new(run),
            snapshot,
            history: vec![created_event],
            node_index,
        }
    }
}

struct RuntimeInner<S: WorkflowStore> {
    store: Arc<S>,
    activities: ActivityRegistry,
    active: Mutex<HashMap<RunId, CancellationToken>>,
    resources: Mutex<Vec<HeldResources>>,
    resource_changed: tokio::sync::Notify,
    run_notifiers: Mutex<HashMap<RunId, Arc<tokio::sync::Notify>>>,
    cached_runs: Mutex<HashMap<RunId, CachedRun>>,
    state_listener: Option<WorkflowStateListener>,
}

struct HeldResources {
    run_id: RunId,
    node: super::model::NodeKey,
    claims: Vec<ResourceClaim>,
}

pub struct DurableWorkflowRuntime<S: WorkflowStore> {
    inner: Arc<RuntimeInner<S>>,
}

struct PreparedNode {
    node: NodeSpec,
    attempt: u32,
    execution: PreparedExecution,
    cancel_token: CancellationToken,
}

enum PreparedExecution {
    Activity {
        kind: String,
        invocation: ActivityInvocation,
    },
    Timer {
        fire_at: String,
    },
    Child {
        request: StartRun,
    },
    Loop {
        body: Box<WorkflowSpec>,
        max_iterations: u32,
        exit_field: String,
        exit_value: String,
        initial_input: Value,
        scope: super::model::RunScope,
        request_id: String,
        node_key: NodeKey,
    },
    Immediate(ActivityOutcome),
}

impl<S: WorkflowStore> Clone for DurableWorkflowRuntime<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S: WorkflowStore> DurableWorkflowRuntime<S> {
    pub fn new(store: Arc<S>, activities: ActivityRegistry) -> Self {
        Self::new_with_listener(store, activities, None)
    }

    pub fn new_with_listener(
        store: Arc<S>,
        activities: ActivityRegistry,
        state_listener: Option<WorkflowStateListener>,
    ) -> Self {
        Self {
            inner: Arc::new(RuntimeInner {
                store,
                activities,
                active: Mutex::new(HashMap::new()),
                resources: Mutex::new(Vec::new()),
                resource_changed: tokio::sync::Notify::new(),
                run_notifiers: Mutex::new(HashMap::new()),
                cached_runs: Mutex::new(HashMap::new()),
                state_listener,
            }),
        }
    }

    pub fn run_notifier(&self, run_id: &RunId) -> Arc<tokio::sync::Notify> {
        self.inner
            .run_notifiers
            .lock()
            .entry(run_id.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Notify::new()))
            .clone()
    }

    fn notify_run(&self, run_id: &RunId) {
        let notify = self.inner.run_notifiers.lock().get(run_id).cloned();
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }

    fn load_cached(&self, run_id: &RunId) -> Result<(Arc<StoredRun>, Arc<RunSnapshot>)> {
        {
            let cache = self.inner.cached_runs.lock();
            if let Some(entry) = cache.get(run_id) {
                return Ok((entry.run.clone(), entry.snapshot.clone()));
            }
        }
        let run = self.inner.store.load(run_id)?;
        let history = self.inner.store.history(run_id, None)?;
        let cached = CachedRun::from_loaded(run, history)?;
        let pair = (cached.run.clone(), cached.snapshot.clone());
        let mut cache = self.inner.cached_runs.lock();
        cache.insert(run_id.clone(), cached);
        self.evict_excess_terminal_cache(&mut cache);
        Ok(pair)
    }

    fn with_cached<R>(&self, run_id: &RunId, f: impl FnOnce(&CachedRun) -> R) -> Result<R> {
        {
            let cache = self.inner.cached_runs.lock();
            if let Some(entry) = cache.get(run_id) {
                return Ok(f(entry));
            }
        }
        let run = self.inner.store.load(run_id)?;
        let history = self.inner.store.history(run_id, None)?;
        let cached = CachedRun::from_loaded(run, history)?;
        let result = f(&cached);
        let mut cache = self.inner.cached_runs.lock();
        cache.insert(run_id.clone(), cached);
        self.evict_excess_terminal_cache(&mut cache);
        Ok(result)
    }

    fn invalidate_cache(&self, run_id: &RunId) {
        self.inner.cached_runs.lock().remove(run_id);
    }

    fn evict_excess_terminal_cache(&self, cache: &mut HashMap<RunId, CachedRun>) {
        if cache.len() <= MAX_CACHED_TERMINAL_RUNS {
            return;
        }
        let active_keys: std::collections::HashSet<RunId> =
            self.inner.active.lock().keys().cloned().collect();
        let victims: Vec<RunId> = cache
            .iter()
            .filter(|(id, entry)| entry.snapshot.status.is_terminal() && !active_keys.contains(*id))
            .take(cache.len().saturating_sub(MAX_CACHED_TERMINAL_RUNS))
            .map(|(id, _)| id.clone())
            .collect();
        for id in victims {
            cache.remove(&id);
        }
    }

    fn clear_run_notifier_if_terminal(&self, run_id: &RunId) {
        let is_terminal = self
            .with_cached(run_id, |entry| entry.snapshot.status.is_terminal())
            .unwrap_or(false);
        if is_terminal {
            self.inner.run_notifiers.lock().remove(run_id);
            let mut cache = self.inner.cached_runs.lock();
            self.evict_excess_terminal_cache(&mut cache);
        }
    }

    fn append_events(
        &self,
        run_id: &RunId,
        expected_last_sequence: u64,
        events: Vec<WorkflowEventKind>,
    ) -> Result<Vec<super::model::WorkflowEvent>> {
        let appended = match self
            .inner
            .store
            .append(run_id, expected_last_sequence, events)
        {
            Ok(appended) => appended,
            Err(error) => {
                if is_history_conflict(&error) {
                    self.invalidate_cache(run_id);
                }
                return Err(error);
            }
        };

        // Incremental O(k) in-memory state transition: zero SQLite reloads, zero full replays,
        // zero per-call HashMap allocations, and zero-copy Arc::make_mut when unshared!
        let snapshot_for_listener = {
            let mut cache = self.inner.cached_runs.lock();
            if let Some(entry) = cache.get_mut(run_id) {
                if entry.snapshot.last_sequence == expected_last_sequence {
                    if apply_events_with_index(
                        &entry.run,
                        Some(&entry.node_index),
                        Arc::make_mut(&mut entry.snapshot),
                        &appended,
                    )
                    .is_ok()
                    {
                        entry.history.extend_from_slice(&appended);
                        self.inner
                            .state_listener
                            .as_ref()
                            .map(|_| Arc::clone(&entry.snapshot))
                    } else {
                        cache.remove(run_id);
                        None
                    }
                } else {
                    cache.remove(run_id);
                    None
                }
            } else {
                None
            }
        };

        self.notify_run(run_id);
        if let Some(listener) = &self.inner.state_listener {
            if let Some(snapshot) = snapshot_for_listener {
                listener(snapshot.as_ref(), &appended);
            } else if let Ok((_, snapshot)) = self.load_cached(run_id) {
                listener(snapshot.as_ref(), &appended);
            }
        }
        Ok(appended)
    }

    fn spawn_drive(&self, run_id: RunId) {
        let cancel_token = {
            let mut active = self.inner.active.lock();
            if active.contains_key(&run_id) {
                return;
            }
            let token = CancellationToken::new();
            active.insert(run_id.clone(), token.clone());
            token
        };
        let runtime = self.clone();
        tokio::spawn(async move {
            if let Err(error) = runtime.drive(&run_id, cancel_token).await {
                let _ = runtime.fail_run(&run_id, error.to_string());
            }
            runtime.release_run_resources(&run_id);
            runtime.inner.active.lock().remove(&run_id);
            runtime.notify_run(&run_id);
            runtime.clear_run_notifier_if_terminal(&run_id);
        });
    }

    async fn drive(&self, run_id: &RunId, cancel_token: CancellationToken) -> Result<()> {
        let mut active = FuturesUnordered::new();
        loop {
            let (run, snapshot) = self.load_cached(run_id)?;

            if snapshot.status.is_terminal()
                || matches!(snapshot.status, RunStatus::Paused | RunStatus::Waiting)
            {
                return Ok(());
            }

            if snapshot.status == RunStatus::Pending {
                let last_seq = snapshot.last_sequence;
                drop(snapshot);
                match self.append_events(run_id, last_seq, vec![WorkflowEventKind::RunStarted]) {
                    Ok(_) => {}
                    Err(error) if is_history_conflict(&error) => continue,
                    Err(error) => return Err(error),
                }
                continue;
            }

            let to_skip = skippable_nodes(&run.manifest.program, &snapshot);
            if !to_skip.is_empty() {
                let last_seq = snapshot.last_sequence;
                drop(snapshot);
                let skip_events = to_skip
                    .into_iter()
                    .map(|(node, reason)| WorkflowEventKind::NodeSkipped { node, reason })
                    .collect();
                match self.append_events(run_id, last_seq, skip_events) {
                    Ok(_) => continue,
                    Err(error) if is_history_conflict(&error) => continue,
                    Err(error) => return Err(error),
                }
            }

            let ready = ready_nodes(&run.manifest.program, &snapshot);
            let max_concurrency = run.manifest.program.policy.max_concurrency.max(1);
            let mut scheduled_any = false;
            let mut history_conflicted = false;
            let mut next_retry_delay = None;
            let resource_notification = self.inner.resource_changed.notified();

            // Batch-schedule ALL ready nodes up to `max_concurrency` in a SINGLE
            // SQLite transaction & single state transition!
            let mut batch_nodes: Vec<NodeSpec> = Vec::new();
            let slots = max_concurrency.saturating_sub(active.len());
            if slots > 0 && !ready.is_empty() {
                let delays_and_specs = self.with_cached(run_id, |cached| {
                    let mut selected = Vec::with_capacity(slots.min(ready.len()));
                    let mut min_delay: Option<std::time::Duration> = None;
                    for node_key in &ready {
                        if selected.len() >= slots {
                            break;
                        }
                        let Some(&idx) = cached.node_index.get(node_key) else {
                            continue;
                        };
                        let node = &cached.run.manifest.program.nodes[idx];
                        if let Some(delay) = retry_delay(&cached.history, &node.key) {
                            min_delay = Some(min_delay.map_or(delay, |cur| cur.min(delay)));
                            continue;
                        }
                        selected.push(node.clone());
                    }
                    (selected, min_delay)
                })?;
                next_retry_delay = delays_and_specs.1;
                for node in delays_and_specs.0 {
                    if self.try_acquire_resources(&run.run_id, &run.scope.workspace, &node) {
                        batch_nodes.push(node);
                    }
                }
            }

            if !batch_nodes.is_empty() {
                let last_seq = snapshot.last_sequence;
                match self.prepare_node_batch(
                    &run,
                    snapshot,
                    &batch_nodes,
                    last_seq,
                    cancel_token.clone(),
                ) {
                    Ok(prepared_list) => {
                        for prepared in prepared_list {
                            active.push(self.invoke_prepared(prepared));
                            scheduled_any = true;
                        }
                    }
                    Err(error) if is_history_conflict(&error) => {
                        for node in &batch_nodes {
                            self.release_node_resources(&run.run_id, &node.key);
                        }
                        history_conflicted = true;
                    }
                    Err(error) => {
                        for node in &batch_nodes {
                            self.release_node_resources(&run.run_id, &node.key);
                        }
                        return Err(error);
                    }
                }
            } else {
                drop(snapshot);
            }

            if history_conflicted {
                continue;
            }

            if let Some(first_done) = active.next().await {
                let mut completed = vec![first_done];
                while let Some(Some(more)) = active.next().now_or_never() {
                    completed.push(more);
                }
                let mut ok_outcomes = Vec::with_capacity(completed.len());
                let mut first_err: Option<anyhow::Error> = None;
                let mut release_keys = Vec::with_capacity(completed.len());
                for (node, attempt, outcome) in completed {
                    release_keys.push(node.key.clone());
                    match outcome {
                        Ok(outcome) => ok_outcomes.push((node, attempt, outcome)),
                        Err(err) if first_err.is_none() => first_err = Some(err),
                        Err(_) => {}
                    }
                }
                let persisted = if ok_outcomes.is_empty() {
                    Ok(())
                } else {
                    self.persist_outcomes_batch(&run, &ok_outcomes)
                };
                for key in &release_keys {
                    self.release_node_resources(&run.run_id, key);
                }
                persisted?;
                if let Some(err) = first_err {
                    return Err(err);
                }
                continue;
            }

            if !ready.is_empty() && !scheduled_any {
                if let Some(delay) = next_retry_delay {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = resource_notification => {}
                        _ = cancel_token.cancelled() => return Ok(()),
                    }
                } else {
                    tokio::select! {
                        _ = resource_notification => {}
                        _ = cancel_token.cancelled() => return Ok(()),
                    }
                }
                continue;
            }

            let (_, snapshot) = self.load_cached(run_id)?;
            if snapshot.nodes.values().all(|node| {
                matches!(node.status, NodeStatus::Succeeded | NodeStatus::Skipped)
                    || (matches!(
                        run.manifest.program.policy.on_failure,
                        super::model::FailurePolicy::Continue
                    ) && node.status == NodeStatus::Failed)
            }) {
                let output = resolve_final_output(&run, &snapshot)?;
                let last_seq = snapshot.last_sequence;
                drop(snapshot);
                match self.append_events(
                    run_id,
                    last_seq,
                    vec![WorkflowEventKind::RunCompleted { output }],
                ) {
                    Ok(_) => {}
                    Err(error) if is_history_conflict(&error) => continue,
                    Err(error) => return Err(error),
                }
                return Ok(());
            }

            if matches!(
                run.manifest.program.policy.on_failure,
                super::model::FailurePolicy::Abort
            ) && let Some(failed) = snapshot.nodes.values().find(|node| {
                matches!(
                    node.status,
                    super::model::NodeStatus::Failed | super::model::NodeStatus::NeedsAttention
                )
            }) {
                let fail_err = failed.error.clone();
                let last_seq = snapshot.last_sequence;
                drop(snapshot);
                match self.append_events(
                    run_id,
                    last_seq,
                    vec![WorkflowEventKind::RunFailed { error: fail_err }],
                ) {
                    Ok(_) => {}
                    Err(error) if is_history_conflict(&error) => continue,
                    Err(error) => return Err(error),
                }
            }
            return Ok(());
        }
    }

    fn try_acquire_resources(&self, run_id: &RunId, workspace: &str, node: &NodeSpec) -> bool {
        if node.resources.is_empty() {
            return true;
        }
        let scoped_claims: Vec<ResourceClaim> = node
            .resources
            .iter()
            .map(|claim| ResourceClaim {
                resource: if claim.resource == "workspace" && !workspace.is_empty() {
                    format!("workspace:{workspace}")
                } else {
                    claim.resource.clone()
                },
                exclusive: claim.exclusive,
            })
            .collect();
        let mut held = self.inner.resources.lock();
        let conflicts = scoped_claims.iter().any(|claim| {
            held.iter().any(|holder| {
                holder.claims.iter().any(|existing| {
                    existing.resource == claim.resource && (existing.exclusive || claim.exclusive)
                })
            })
        });
        if conflicts {
            return false;
        }
        held.push(HeldResources {
            run_id: run_id.clone(),
            node: node.key.clone(),
            claims: scoped_claims,
        });
        true
    }

    fn release_node_resources(&self, run_id: &RunId, node: &super::model::NodeKey) {
        self.inner
            .resources
            .lock()
            .retain(|holder| &holder.run_id != run_id || &holder.node != node);
        self.inner.resource_changed.notify_waiters();
    }

    fn release_run_resources(&self, run_id: &RunId) {
        self.inner
            .resources
            .lock()
            .retain(|holder| &holder.run_id != run_id);
        self.inner.resource_changed.notify_waiters();
    }

    async fn reconcile_interrupted(&self, run_id: &RunId) -> Result<()> {
        // Recovery always reloads authoritative state from the durable store.
        self.invalidate_cache(run_id);
        let run = self.inner.store.load(run_id)?;
        let history = self.inner.store.history(run_id, None)?;
        let snapshot = replay(&run, &history)?;
        let interrupted: Vec<_> = run
            .manifest
            .program
            .nodes
            .iter()
            .filter(|node| {
                snapshot.nodes.get(&node.key).is_some_and(|state| {
                    matches!(state.status, NodeStatus::Scheduled | NodeStatus::Running)
                })
            })
            .cloned()
            .collect();
        let mut last_sequence = snapshot.last_sequence;

        for node in interrupted {
            let state = snapshot
                .nodes
                .get(&node.key)
                .ok_or_else(|| anyhow::anyhow!("interrupted node is missing: {}", node.key.0))?;
            let scheduled = history.iter().rev().find_map(|event| match &event.kind {
                WorkflowEventKind::NodeScheduled {
                    node: scheduled_node,
                    node_instance_id,
                    attempt_id,
                    attempt,
                    effect_key,
                } if scheduled_node == &node.key && attempt == &state.attempt => Some((
                    node_instance_id.clone(),
                    attempt_id.clone(),
                    effect_key.clone(),
                )),
                _ => None,
            });
            let (node_instance_id, attempt_id, effect_key) = scheduled.ok_or_else(|| {
                anyhow::anyhow!("interrupted node '{}' has no scheduled attempt", node.key.0)
            })?;
            let input = self.resolve_inputs(&node.inputs, &run, &snapshot)?;
            let disposition = match &node.kind {
                NodeKind::Activity { kind, config } => {
                    let adapter = self.inner.activities.get(kind)?;
                    adapter
                        .recover(ActivityInvocation {
                            run_id: run.run_id.clone(),
                            node: node.key.clone(),
                            node_instance_id,
                            attempt_id,
                            attempt: state.attempt,
                            effect_key,
                            effect: node.effect,
                            config: config.clone(),
                            input,
                            scope: run.scope.clone(),
                            cancel_token: CancellationToken::new(),
                        })
                        .await?
                }
                _ => RecoveryDisposition::Retry,
            };
            let events = match disposition {
                RecoveryDisposition::Retry => {
                    let can_retry = state.attempt < node.retry.max_attempts.max(1)
                        && matches!(node.effect, EffectPolicy::Pure | EffectPolicy::ReadOnly);
                    let mut events = vec![WorkflowEventKind::NodeFailed {
                        node: node.key.clone(),
                        error: "activity attempt was interrupted".to_string(),
                        retryable: can_retry,
                    }];
                    if can_retry {
                        events.push(WorkflowEventKind::RetryScheduled {
                            node: node.key.clone(),
                            next_attempt: state.attempt + 1,
                            retry_at: retry_at(node.retry.backoff_ms),
                        });
                    }
                    events
                }
                RecoveryDisposition::Wait => vec![WorkflowEventKind::NodeWaiting {
                    node: node.key.clone(),
                    signal: "activity_recovery".to_string(),
                    prompt: String::new(),
                }],
                RecoveryDisposition::NeedsAttention { reason } => {
                    vec![WorkflowEventKind::NodeNeedsAttention {
                        node: node.key.clone(),
                        reason,
                    }]
                }
            };
            let appended = self.append_events(run_id, last_sequence, events)?;
            last_sequence = appended
                .last()
                .map(|event| event.sequence)
                .unwrap_or(last_sequence);
        }
        Ok(())
    }

    fn prepare_node_batch(
        &self,
        run: &StoredRun,
        snapshot: Arc<RunSnapshot>,
        nodes: &[NodeSpec],
        expected_last_sequence: u64,
        cancel_token: CancellationToken,
    ) -> Result<Vec<PreparedNode>> {
        let mut scheduled_events = Vec::with_capacity(nodes.len() * 2);
        let mut prepared_list = Vec::with_capacity(nodes.len());

        for node in nodes {
            let attempt = snapshot
                .nodes
                .get(&node.key)
                .map(|state| state.attempt + 1)
                .unwrap_or(1);
            let node_instance_id = format!("{}:{}", run.run_id.0, node.key.0);
            let attempt_id = format!("{node_instance_id}:{attempt}");
            let effect_key = format!("{}:{}", run.request_id, node.key.0);
            scheduled_events.push(WorkflowEventKind::NodeScheduled {
                node: node.key.clone(),
                node_instance_id: node_instance_id.clone(),
                attempt_id: attempt_id.clone(),
                attempt,
                effect_key: effect_key.clone(),
            });
            scheduled_events.push(WorkflowEventKind::AttemptStarted {
                node: node.key.clone(),
                attempt_id: attempt_id.clone(),
            });
            let timer_fire_at = if let NodeKind::Timer { delay_ms } = &node.kind {
                let prior = self.with_cached(&run.run_id, |cached| {
                    cached
                        .history
                        .iter()
                        .rev()
                        .find_map(|event| match &event.kind {
                            WorkflowEventKind::TimerScheduled {
                                node: scheduled_node,
                                fire_at,
                            } if scheduled_node == &node.key => Some(fire_at.clone()),
                            _ => None,
                        })
                })?;
                let fire_at = prior.unwrap_or_else(|| {
                    (Utc::now() + chrono::Duration::milliseconds(*delay_ms as i64)).to_rfc3339()
                });
                scheduled_events.push(WorkflowEventKind::TimerScheduled {
                    node: node.key.clone(),
                    fire_at: fire_at.clone(),
                });
                Some(fire_at)
            } else {
                None
            };

            let input = self.resolve_inputs(&node.inputs, run, &snapshot)?;
            let execution = match &node.kind {
                NodeKind::Activity { kind, config } => PreparedExecution::Activity {
                    kind: kind.clone(),
                    invocation: ActivityInvocation {
                        run_id: run.run_id.clone(),
                        node: node.key.clone(),
                        node_instance_id,
                        attempt_id,
                        attempt,
                        effect_key,
                        effect: node.effect,
                        config: config.clone(),
                        input,
                        scope: run.scope.clone(),
                        cancel_token: cancel_token.child_token(),
                    },
                },
                NodeKind::Output => PreparedExecution::Immediate(ActivityOutcome::Completed {
                    output: match input {
                        Value::Object(mut fields) if fields.len() == 1 => {
                            fields.remove("value").unwrap_or(Value::Object(fields))
                        }
                        other => other,
                    },
                    artifacts: Vec::new(),
                }),
                NodeKind::Choice { config } => {
                    let output = evaluate_choice(config, input, &snapshot);
                    PreparedExecution::Immediate(ActivityOutcome::Completed {
                        output,
                        artifacts: Vec::new(),
                    })
                }
                NodeKind::WaitSignal { name } => {
                    let prompt = input
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    PreparedExecution::Immediate(ActivityOutcome::Suspended {
                        signal: name.clone(),
                        prompt,
                    })
                }
                NodeKind::Timer { .. } => PreparedExecution::Timer {
                    fire_at: timer_fire_at
                        .ok_or_else(|| anyhow::anyhow!("timer fire time was not scheduled"))?,
                },
                NodeKind::ChildWorkflow { revision_id } => {
                    let mut child_scope = run.scope.clone();
                    child_scope.parent_run_id = run.run_id.0.clone();
                    child_scope.continuation_key = node.key.0.clone();
                    child_scope.trigger = "child_workflow".to_string();
                    PreparedExecution::Child {
                        request: StartRun {
                            request_id: format!("child:{}:{}", run.request_id, node.key.0),
                            source: WorkflowSource::Published(revision_id.clone()),
                            input,
                            scope: child_scope,
                        },
                    }
                }
                NodeKind::Loop {
                    body,
                    max_iterations,
                    exit_field,
                    exit_value,
                } => {
                    let mut loop_scope = run.scope.clone();
                    loop_scope.parent_run_id = run.run_id.0.clone();
                    loop_scope.continuation_key = node.key.0.clone();
                    if loop_scope.trigger.is_empty() {
                        loop_scope.trigger = "loop_workflow".to_string();
                    }
                    let mut initial_input = input;
                    if let Value::Object(ref mut obj) = initial_input {
                        if !obj.contains_key("input") {
                            obj.insert("input".to_string(), run.input.clone());
                        }
                        for (k, v) in &snapshot.state {
                            obj.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                    PreparedExecution::Loop {
                        body: body.clone(),
                        max_iterations: (*max_iterations).max(1),
                        exit_field: exit_field.clone(),
                        exit_value: exit_value.clone(),
                        initial_input,
                        scope: loop_scope,
                        request_id: run.request_id.clone(),
                        node_key: node.key.clone(),
                    }
                }
                NodeKind::ForEach { .. } => PreparedExecution::Immediate(ActivityOutcome::Failed {
                    error: format!(
                        "workflow node kind is not enabled in V1: {}",
                        node_kind_name(&node.kind)
                    ),
                    retryable: false,
                }),
            };
            prepared_list.push(PreparedNode {
                node: node.clone(),
                attempt,
                execution,
                cancel_token: cancel_token.clone(),
            });
        }

        // Release local Arc before appending so `Arc::make_mut` mutates in place (zero clone!).
        drop(snapshot);
        // Persist the entire batch in ONE SQLite transaction!
        self.append_events(&run.run_id, expected_last_sequence, scheduled_events)?;

        Ok(prepared_list)
    }

    async fn invoke_prepared(
        &self,
        prepared: PreparedNode,
    ) -> (NodeSpec, u32, Result<ActivityOutcome>) {
        let cancellation = prepared.cancel_token.clone();
        let child_handles_cancellation = matches!(
            &prepared.execution,
            PreparedExecution::Child { .. } | PreparedExecution::Loop { .. }
        );
        let execution = async {
            match prepared.execution {
                PreparedExecution::Activity { kind, invocation } => {
                    let adapter = match self.inner.activities.get(&kind) {
                        Ok(adapter) => adapter,
                        Err(error) => return Err(error),
                    };
                    let result = if let Some(timeout_ms) = prepared.node.timeout_ms {
                        let activity_cancel = invocation.cancel_token.clone();
                        match tokio::time::timeout(
                            std::time::Duration::from_millis(timeout_ms),
                            adapter.invoke(invocation),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => {
                                activity_cancel.cancel();
                                Ok(ActivityOutcome::Failed {
                                    error: format!(
                                        "workflow activity '{}' timed out after {timeout_ms}ms",
                                        prepared.node.key.0
                                    ),
                                    retryable: true,
                                })
                            }
                        }
                    } else {
                        adapter.invoke(invocation).await
                    };
                    match result {
                        Ok(outcome) => Ok(outcome),
                        Err(error) => Ok(ActivityOutcome::Failed {
                            error: error.to_string(),
                            retryable: true,
                        }),
                    }
                }
                PreparedExecution::Immediate(outcome) => Ok(outcome),
                PreparedExecution::Timer { fire_at } => {
                    let deadline = chrono::DateTime::parse_from_rfc3339(&fire_at)
                        .map(|value| value.with_timezone(&Utc))
                        .context("invalid persisted timer deadline");
                    match deadline {
                        Ok(deadline) => {
                            if let Ok(remaining) = (deadline - Utc::now()).to_std() {
                                tokio::time::sleep(remaining).await;
                            }
                            Ok(ActivityOutcome::Completed {
                                output: serde_json::json!({ "fired_at": Utc::now().to_rfc3339() }),
                                artifacts: Vec::new(),
                            })
                        }
                        Err(error) => Err(error),
                    }
                }
                PreparedExecution::Child { request } => {
                    let receipt = self.start(request).await?;
                    let notifier = self.run_notifier(&receipt.run_id);
                    loop {
                        let notified = notifier.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        let observation = self
                            .observe(ObserveRun {
                                run_id: receipt.run_id.clone(),
                                after_sequence: None,
                            })
                            .await?;
                        if observation.snapshot.status.is_terminal() {
                            return Ok(match observation.snapshot.status {
                                RunStatus::Succeeded => ActivityOutcome::Completed {
                                    output: observation.snapshot.output,
                                    artifacts: Vec::new(),
                                },
                                RunStatus::NeedsAttention => ActivityOutcome::OutcomeUnknown {
                                    reason: observation.snapshot.error,
                                },
                                RunStatus::Failed | RunStatus::Cancelled => {
                                    ActivityOutcome::Failed {
                                        error: observation.snapshot.error,
                                        retryable: false,
                                    }
                                }
                                _ => unreachable!("terminal status handled above"),
                            });
                        }
                        tokio::select! {
                            _ = cancellation.cancelled() => {
                                let _ = self.command(
                                    &receipt.run_id,
                                    WorkflowCommand::Cancel {
                                        command_id: format!(
                                            "parent-cancel:{}:{}",
                                            prepared.node.key.0,
                                            receipt.run_id.0
                                        ),
                                        reason: "parent workflow was cancelled".to_string(),
                                    },
                                ).await;
                                return Err(anyhow::anyhow!("parent workflow was cancelled"));
                            }
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                        }
                    }
                }
                PreparedExecution::Loop {
                    body,
                    max_iterations,
                    exit_field,
                    exit_value,
                    initial_input,
                    scope,
                    request_id,
                    node_key,
                } => {
                    let mut iteration_outputs = Vec::new();
                    let mut last_output = Value::Null;
                    let mut exited_early = false;
                    let mut total_metrics = NodeMetrics::default();
                    let mut carry_state: Map<String, Value> =
                        initial_input.as_object().cloned().unwrap_or_default();

                    for iter in 1..=max_iterations {
                        if cancellation.is_cancelled() {
                            return Err(anyhow::anyhow!("workflow loop cancelled"));
                        }
                        let mut iter_input = carry_state.clone();
                        iter_input.insert("iteration".to_string(), Value::from(iter));
                        iter_input
                            .insert("max_iterations".to_string(), Value::from(max_iterations));
                        iter_input.insert("previous_output".to_string(), last_output.clone());

                        let receipt = self
                            .start(StartRun {
                                request_id: format!("loop:{}:{}:{}", request_id, node_key.0, iter),
                                source: WorkflowSource::Inline((*body).clone()),
                                input: Value::Object(iter_input),
                                scope: scope.clone(),
                            })
                            .await?;
                        let notifier = self.run_notifier(&receipt.run_id);
                        let observation = loop {
                            let notified = notifier.notified();
                            tokio::pin!(notified);
                            notified.as_mut().enable();
                            let obs = self
                                .observe(ObserveRun {
                                    run_id: receipt.run_id.clone(),
                                    after_sequence: None,
                                })
                                .await?;
                            if obs.snapshot.status.is_terminal() {
                                break obs;
                            }
                            tokio::select! {
                                _ = cancellation.cancelled() => {
                                    let _ = self.command(
                                        &receipt.run_id,
                                        WorkflowCommand::Cancel {
                                            command_id: format!("loop-cancel:{}:{}", node_key.0, receipt.run_id.0),
                                            reason: "parent workflow loop was cancelled".to_string(),
                                        },
                                    ).await;
                                    return Err(anyhow::anyhow!("parent workflow loop was cancelled"));
                                }
                                _ = &mut notified => {}
                                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                            }
                        };

                        for child_node in observation.snapshot.nodes.values() {
                            total_metrics.token_input = total_metrics
                                .token_input
                                .saturating_add(child_node.metrics.token_input);
                            total_metrics.token_output = total_metrics
                                .token_output
                                .saturating_add(child_node.metrics.token_output);
                            total_metrics.latency_ms = total_metrics
                                .latency_ms
                                .saturating_add(child_node.metrics.latency_ms);
                            total_metrics.iterations = total_metrics
                                .iterations
                                .saturating_add(child_node.metrics.iterations);
                            if total_metrics.model_used.is_empty()
                                && !child_node.metrics.model_used.is_empty()
                            {
                                total_metrics.model_used = child_node.metrics.model_used.clone();
                            }
                        }

                        match observation.snapshot.status {
                            RunStatus::Succeeded => {
                                let readable =
                                    extract_readable_output(&observation.snapshot.output);
                                for (k, v) in &observation.snapshot.state {
                                    carry_state.insert(k.clone(), v.clone());
                                }
                                last_output = readable.clone();
                                iteration_outputs.push(serde_json::json!({
                                    "iteration": iter,
                                    "output": readable,
                                    "run_id": receipt.run_id.0,
                                }));
                                if should_exit_loop(
                                    &last_output,
                                    &observation.snapshot.state,
                                    &exit_field,
                                    &exit_value,
                                ) {
                                    exited_early = true;
                                    break;
                                }
                            }
                            RunStatus::NeedsAttention => {
                                return Ok(ActivityOutcome::OutcomeUnknown {
                                    reason: observation.snapshot.error,
                                });
                            }
                            RunStatus::Failed | RunStatus::Cancelled => {
                                return Ok(ActivityOutcome::Failed {
                                    error: if observation.snapshot.error.is_empty() {
                                        format!("loop iteration {iter} failed")
                                    } else {
                                        observation.snapshot.error
                                    },
                                    retryable: false,
                                });
                            }
                            _ => unreachable!("terminal status handled above"),
                        }
                    }

                    Ok(ActivityOutcome::Completed {
                        output: serde_json::json!({
                            "output": last_output,
                            "iterations": iteration_outputs.len(),
                            "exited_early": exited_early,
                            "history": iteration_outputs,
                            "metrics": total_metrics,
                        }),
                        artifacts: Vec::new(),
                    })
                }
            }
        };
        let outcome = if child_handles_cancellation {
            execution.await
        } else {
            tokio::select! {
                _ = cancellation.cancelled() => Err(anyhow::anyhow!("workflow run cancelled")),
                outcome = execution => outcome,
            }
        };
        (prepared.node, prepared.attempt, outcome)
    }

    fn persist_outcomes_batch(
        &self,
        run: &StoredRun,
        outcomes: &[(NodeSpec, u32, ActivityOutcome)],
    ) -> Result<()> {
        let retry_deadlines: Vec<String> = outcomes
            .iter()
            .map(|(node, _, _)| retry_at(node.retry.backoff_ms))
            .collect();
        for _ in 0..16 {
            let (terminal, latest, events) = self.with_cached(&run.run_id, |cached| {
                if cached.snapshot.status.is_terminal() {
                    return (true, cached.snapshot.last_sequence, Vec::new());
                }
                let mut batch = Vec::with_capacity(outcomes.len() * 2);
                for (idx, (node, attempt, outcome)) in outcomes.iter().enumerate() {
                    let node_done = cached.snapshot.nodes.get(&node.key).is_some_and(|state| {
                        matches!(
                            state.status,
                            NodeStatus::Succeeded | NodeStatus::NeedsAttention
                        )
                    });
                    if node_done {
                        continue;
                    }
                    match outcome {
                        ActivityOutcome::Completed { output, artifacts } => {
                            if matches!(node.kind, NodeKind::Timer { .. }) {
                                batch.push(WorkflowEventKind::TimerFired {
                                    node: node.key.clone(),
                                    fired_at: Utc::now().to_rfc3339(),
                                });
                            }
                            batch.push(WorkflowEventKind::NodeCompleted {
                                node: node.key.clone(),
                                output: output.clone(),
                                artifacts: artifacts.clone(),
                            });
                        }
                        ActivityOutcome::Failed { error, retryable } => {
                            let can_retry = *retryable
                                && *attempt < node.retry.max_attempts.max(1)
                                && matches!(
                                    node.effect,
                                    EffectPolicy::Pure | EffectPolicy::ReadOnly
                                );
                            batch.push(WorkflowEventKind::NodeFailed {
                                node: node.key.clone(),
                                error: error.clone(),
                                retryable: can_retry,
                            });
                            if can_retry {
                                batch.push(WorkflowEventKind::RetryScheduled {
                                    node: node.key.clone(),
                                    next_attempt: attempt + 1,
                                    retry_at: retry_deadlines[idx].clone(),
                                });
                            }
                        }
                        ActivityOutcome::Suspended { signal, prompt } => {
                            if let Some((command_id, name, payload)) =
                                pending_signal(&cached.history, &node.key, signal)
                            {
                                batch.push(WorkflowEventKind::SignalConsumed {
                                    node: node.key.clone(),
                                    command_id: command_id.clone(),
                                    name: name.clone(),
                                });
                                batch.push(WorkflowEventKind::NodeCompleted {
                                    node: node.key.clone(),
                                    output: serde_json::json!({
                                        "signal": name,
                                        "payload": payload,
                                        "command_id": command_id,
                                    }),
                                    artifacts: Vec::new(),
                                });
                            } else {
                                batch.push(WorkflowEventKind::NodeWaiting {
                                    node: node.key.clone(),
                                    signal: signal.clone(),
                                    prompt: prompt.clone(),
                                });
                            }
                        }
                        ActivityOutcome::OutcomeUnknown { reason } => {
                            batch.push(WorkflowEventKind::NodeNeedsAttention {
                                node: node.key.clone(),
                                reason: reason.clone(),
                            });
                        }
                    }
                }
                (false, cached.snapshot.last_sequence, batch)
            })?;
            if terminal || events.is_empty() {
                return Ok(());
            }
            match self.append_events(&run.run_id, latest, events) {
                Ok(_) => return Ok(()),
                Err(error) if is_history_conflict(&error) => continue,
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!(
            "workflow outcomes batch ({} nodes) could not be persisted after repeated history conflicts",
            outcomes.len()
        )
    }

    fn resolve_inputs(
        &self,
        inputs: &BTreeMap<String, super::model::ValueExpr>,
        run: &StoredRun,
        snapshot: &super::model::RunSnapshot,
    ) -> Result<Value> {
        let fields: Result<Map<String, Value>> = inputs
            .iter()
            .map(|(key, expr)| Ok((key.clone(), resolve_value(expr, run, snapshot)?)))
            .collect();
        Ok(Value::Object(fields?))
    }

    fn fail_run(&self, run_id: &RunId, error: String) -> Result<()> {
        let (_, snapshot) = self.load_cached(run_id)?;
        if snapshot.status.is_terminal() {
            return Ok(());
        }
        let last_seq = snapshot.last_sequence;
        drop(snapshot);
        self.append_events(
            run_id,
            last_seq,
            vec![WorkflowEventKind::RunFailed { error }],
        )?;
        Ok(())
    }
}

fn retry_at(backoff_ms: u64) -> String {
    (Utc::now() + chrono::Duration::milliseconds(backoff_ms as i64)).to_rfc3339()
}

fn retry_delay(
    history: &[super::model::WorkflowEvent],
    node: &super::model::NodeKey,
) -> Option<std::time::Duration> {
    let retry_at = history.iter().rev().find_map(|event| match &event.kind {
        WorkflowEventKind::RetryScheduled {
            node: retry_node,
            retry_at,
            ..
        } if retry_node == node => Some(retry_at.as_str()),
        WorkflowEventKind::NodeScheduled {
            node: scheduled_node,
            ..
        } if scheduled_node == node => None,
        _ => None,
    })?;
    if retry_at.is_empty() {
        return None;
    }
    let deadline = chrono::DateTime::parse_from_rfc3339(retry_at)
        .ok()?
        .with_timezone(&Utc);
    (deadline - Utc::now()).to_std().ok()
}

fn pending_signal(
    history: &[super::model::WorkflowEvent],
    node: &super::model::NodeKey,
    name: &str,
) -> Option<(String, String, Value)> {
    let consumed = history
        .iter()
        .filter_map(|event| match &event.kind {
            WorkflowEventKind::SignalConsumed {
                node: consumed_node,
                command_id,
                ..
            } if consumed_node == node => Some(command_id.as_str()),
            _ => None,
        })
        .collect::<std::collections::HashSet<_>>();
    history.iter().find_map(|event| match &event.kind {
        WorkflowEventKind::SignalReceived {
            command_id,
            name: received_name,
            payload,
        } if received_name == name && !consumed.contains(command_id.as_str()) => {
            Some((command_id.clone(), received_name.clone(), payload.clone()))
        }
        _ => None,
    })
}

fn node_kind_name(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Activity { .. } => "activity",
        NodeKind::Output => "output",
        NodeKind::Choice { .. } => "choice",
        NodeKind::WaitSignal { .. } => "wait_signal",
        NodeKind::Timer { .. } => "timer",
        NodeKind::ChildWorkflow { .. } => "child_workflow",
        NodeKind::ForEach { .. } => "for_each",
        NodeKind::Loop { .. } => "loop",
    }
}

fn resolve_final_output(run: &StoredRun, snapshot: &RunSnapshot) -> Result<Value> {
    if let super::model::ValueExpr::NodeOutput { node, .. } = &run.manifest.program.result
        && snapshot
            .nodes
            .get(node)
            .is_some_and(|state| state.status == NodeStatus::Skipped)
    {
        // When the designated result node lies on a skipped branch, fall back
        // to the last succeeded node in program order.
        for candidate in run.manifest.program.nodes.iter().rev() {
            if let Some(state) = snapshot.nodes.get(&candidate.key)
                && state.status == NodeStatus::Succeeded
            {
                return Ok(state.output.clone());
            }
        }
        return Ok(Value::Object(
            snapshot
                .state
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ));
    }
    resolve_value(&run.manifest.program.result, run, snapshot).context("resolve workflow result")
}

fn evaluate_choice(config: &Value, input: Value, snapshot: &RunSnapshot) -> Value {
    let router_cfg = config.get("router").unwrap_or(config);
    if let Some(rules) = router_cfg.get("rules").and_then(Value::as_array) {
        let primary = extract_primary_input(&input);
        let default_targets: Vec<Value> = router_cfg
            .get("default")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (idx, rule) in rules.iter().enumerate() {
            let field = rule.get("field").and_then(Value::as_str).unwrap_or("");
            let op = rule.get("op").and_then(Value::as_str).unwrap_or("==");
            let expected = rule.get("value").cloned().unwrap_or(Value::Null);
            let actual = resolve_router_field(field, &primary, &input, &snapshot.state);
            if eval_router_condition(actual.as_ref(), op, &expected) {
                let targets = rule
                    .get("targets")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                return serde_json::json!({
                    "selected": targets,
                    "matched_rule": idx,
                    "output": primary,
                });
            }
        }
        return serde_json::json!({
            "selected": default_targets,
            "matched_rule": Value::Null,
            "output": primary,
        });
    }
    apply_transform(config, input)
}

fn extract_primary_input(input: &Value) -> Value {
    match input {
        Value::Object(fields) if fields.len() == 1 => {
            if let Some(val) = fields
                .get("value")
                .or_else(|| fields.get("upstream"))
                .or_else(|| fields.values().next())
            {
                return extract_readable_output(val);
            }
            input.clone()
        }
        other => extract_readable_output(other),
    }
}

fn resolve_router_field(
    field: &str,
    primary: &Value,
    raw_input: &Value,
    state: &BTreeMap<String, Value>,
) -> Option<Value> {
    let field = field.trim();
    if field.is_empty() || field == "output" || field == "." {
        return Some(primary.clone());
    }
    if let Some(state_key) = field.strip_prefix("state.") {
        if let Some(val) = state.get(state_key) {
            return Some(val.clone());
        }
        if let Some((head, tail)) = state_key.split_once('.') {
            return state
                .get(head)
                .and_then(|root| lookup_dotted_path(root, tail));
        }
        return None;
    }
    if let Some(val) = lookup_dotted_path(primary, field) {
        return Some(val);
    }
    if let Some(val) = lookup_dotted_path(raw_input, field) {
        return Some(val);
    }
    if let Some(val) = state.get(field) {
        return Some(val.clone());
    }
    if let Some((head, tail)) = field.split_once('.') {
        return state
            .get(head)
            .and_then(|root| lookup_dotted_path(root, tail));
    }
    None
}

fn eval_router_condition(actual: Option<&Value>, op: &str, expected: &Value) -> bool {
    match op {
        "exists" => actual.is_some_and(|v| !v.is_null()),
        "empty" => actual.is_none_or(|v| match v {
            Value::Null => true,
            Value::String(s) => s.trim().is_empty(),
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        }),
        "contains" => {
            let Some(actual) = actual else { return false };
            let needle = value_as_comparable_string(expected).to_lowercase();
            value_as_comparable_string(actual)
                .to_lowercase()
                .contains(&needle)
        }
        "not_contains" => !eval_router_condition(actual, "contains", expected),
        "==" => {
            let Some(actual) = actual else { return false };
            compare_values_eq(actual, expected)
        }
        "!=" => !eval_router_condition(actual, "==", expected),
        ">" | ">=" | "<" | "<=" => {
            let Some(actual) = actual else { return false };
            let (Some(a), Some(b)) = (value_as_f64(actual), value_as_f64(expected)) else {
                return false;
            };
            match op {
                ">" => a > b,
                ">=" => a >= b,
                "<" => a < b,
                "<=" => a <= b,
                _ => false,
            }
        }
        _ => false,
    }
}

fn compare_values_eq(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if let (Some(na), Some(nb)) = (value_as_f64(a), value_as_f64(b)) {
        return (na - nb).abs() < f64::EPSILON;
    }
    value_as_comparable_string(a).eq_ignore_ascii_case(&value_as_comparable_string(b))
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_as_comparable_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn should_exit_loop(
    output: &Value,
    state: &BTreeMap<String, Value>,
    exit_field: &str,
    exit_value: &str,
) -> bool {
    if !exit_field.trim().is_empty() {
        let actual =
            lookup_dotted_path(output, exit_field).or_else(|| state.get(exit_field).cloned());
        if let Some(val) = actual {
            if exit_value.trim().is_empty() {
                return match val {
                    Value::Bool(b) => b,
                    Value::Null => false,
                    Value::String(s) => !s.trim().is_empty() && !s.eq_ignore_ascii_case("false"),
                    _ => true,
                };
            }
            return compare_values_eq(&val, &Value::String(exit_value.to_string()));
        }
    }
    if output.get("exit_loop").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if let Some(text) = output.as_str()
        && (text.contains("EXIT_LOOP") || text.contains("[EXIT_LOOP]"))
    {
        return true;
    }
    false
}

fn apply_transform(config: &Value, input: Value) -> Value {
    let value = match input {
        Value::Object(mut fields) if fields.len() == 1 => fields
            .remove("value")
            .or_else(|| fields.remove("upstream"))
            .unwrap_or(Value::Object(fields)),
        other => other,
    };
    let unwrapped = extract_readable_output(&value);
    config
        .get("extract")
        .and_then(Value::as_str)
        .filter(|field| !field.trim().is_empty())
        .and_then(|field| lookup_dotted_path(&unwrapped, field))
        .unwrap_or(unwrapped)
}

#[async_trait]
impl<S: WorkflowStore> WorkflowRuntime for DurableWorkflowRuntime<S> {
    async fn start(&self, request: StartRun) -> Result<StartReceipt> {
        let spec = match request.source {
            WorkflowSource::Inline(spec) => spec,
            WorkflowSource::Published(revision) => self.inner.store.load_revision(&revision)?,
        };
        validate_spec(&spec)?;
        let encoded = serde_json::to_vec(&spec)?;
        let program_hash = hex::encode(Sha256::digest(encoded));
        let run = StoredRun {
            run_id: RunId(uuid::Uuid::new_v4().to_string()),
            request_id: request.request_id,
            manifest: RunManifest {
                program_hash,
                program: spec,
                adapter_versions: self.inner.activities.versions(),
            },
            input: request.input,
            scope: request.scope,
        };
        let run_for_cache = run.clone();
        let created = self.inner.store.create_or_get(CreateStoredRun { run })?;
        if created.created {
            let mut cache = self.inner.cached_runs.lock();
            cache.insert(created.run_id.clone(), CachedRun::from_new(run_for_cache));
            self.evict_excess_terminal_cache(&mut cache);
        }
        self.spawn_drive(created.run_id.clone());
        Ok(StartReceipt {
            run_id: created.run_id,
            created: created.created,
        })
    }

    async fn command(&self, run_id: &RunId, command: WorkflowCommand) -> Result<CommandReceipt> {
        let command_id = command.command_id().to_string();
        for _ in 0..16 {
            enum CommandPlan {
                Rejected(u64),
                Append {
                    last_sequence: u64,
                    events: Vec<WorkflowEventKind>,
                },
            }
            let plan = self.with_cached(run_id, |cached| {
                let snapshot = &cached.snapshot;
                if snapshot.status.is_terminal() {
                    return CommandPlan::Rejected(snapshot.last_sequence);
                }
                if cached.history.iter().any(|event| match &event.kind {
                    WorkflowEventKind::SignalReceived {
                        command_id: existing,
                        ..
                    }
                    | WorkflowEventKind::RunPaused {
                        command_id: existing,
                    }
                    | WorkflowEventKind::RunResumed {
                        command_id: existing,
                    }
                    | WorkflowEventKind::RunCancelled {
                        command_id: existing,
                        ..
                    } => existing == &command_id,
                    _ => false,
                }) {
                    return CommandPlan::Rejected(snapshot.last_sequence);
                }

                let events = match &command {
                    WorkflowCommand::Signal {
                        command_id,
                        name,
                        payload,
                    } => {
                        let mut events = vec![WorkflowEventKind::SignalReceived {
                            command_id: command_id.clone(),
                            name: name.clone(),
                            payload: payload.clone(),
                        }];
                        for node in &cached.run.manifest.program.nodes {
                            if snapshot
                                .nodes
                                .get(&node.key)
                                .is_some_and(|state| state.status == NodeStatus::Waiting)
                                && matches!(
                                    &node.kind,
                                    NodeKind::WaitSignal { name: awaited } if awaited == name
                                )
                            {
                                events.push(WorkflowEventKind::SignalConsumed {
                                    node: node.key.clone(),
                                    command_id: command_id.clone(),
                                    name: name.clone(),
                                });
                                events.push(WorkflowEventKind::NodeCompleted {
                                    node: node.key.clone(),
                                    output: serde_json::json!({
                                        "signal": name,
                                        "payload": payload,
                                        "command_id": command_id,
                                    }),
                                    artifacts: Vec::new(),
                                });
                            }
                        }
                        if events.len() > 1 {
                            events.push(WorkflowEventKind::RunResumed {
                                command_id: command_id.clone(),
                            });
                        }
                        events
                    }
                    WorkflowCommand::Pause { command_id } => {
                        vec![WorkflowEventKind::RunPaused {
                            command_id: command_id.clone(),
                        }]
                    }
                    WorkflowCommand::Resume { command_id } => {
                        vec![WorkflowEventKind::RunResumed {
                            command_id: command_id.clone(),
                        }]
                    }
                    WorkflowCommand::Cancel { command_id, reason } => {
                        vec![WorkflowEventKind::RunCancelled {
                            command_id: command_id.clone(),
                            reason: reason.clone(),
                        }]
                    }
                };
                CommandPlan::Append {
                    last_sequence: snapshot.last_sequence,
                    events,
                }
            })?;

            let (last_sequence, events) = match plan {
                CommandPlan::Rejected(sequence) => {
                    return Ok(CommandReceipt {
                        accepted: false,
                        sequence,
                    });
                }
                CommandPlan::Append {
                    last_sequence,
                    events,
                } => (last_sequence, events),
            };

            let appended = match self.append_events(run_id, last_sequence, events) {
                Ok(appended) => appended,
                Err(error) if is_history_conflict(&error) => continue,
                Err(error) => return Err(error),
            };
            if matches!(command, WorkflowCommand::Cancel { .. }) {
                if let Some(token) = self.inner.active.lock().get(run_id) {
                    token.cancel();
                }
            } else {
                self.spawn_drive(run_id.clone());
            }
            return Ok(CommandReceipt {
                accepted: true,
                sequence: appended
                    .last()
                    .map(|event| event.sequence)
                    .unwrap_or(last_sequence),
            });
        }
        anyhow::bail!(
            "workflow command '{}' could not be persisted after repeated history conflicts",
            command_id
        )
    }

    async fn observe(&self, query: ObserveRun) -> Result<RunObservation> {
        self.with_cached(&query.run_id, |cached| {
            let events = match query.after_sequence {
                None => cached.history.clone(),
                Some(after) => {
                    let start = cached
                        .history
                        .partition_point(|event| event.sequence <= after);
                    cached.history[start..].to_vec()
                }
            };
            RunObservation {
                snapshot: (*cached.snapshot).clone(),
                events,
            }
        })
    }

    async fn recover(&self) -> Result<Vec<RunId>> {
        let runs = self.inner.store.recoverable_runs()?;
        let mut recovered = Vec::new();
        for run_id in runs {
            self.reconcile_interrupted(&run_id).await?;
            let observation = self
                .observe(ObserveRun {
                    run_id: run_id.clone(),
                    after_sequence: None,
                })
                .await?;
            if !observation.snapshot.status.is_terminal() {
                self.spawn_drive(run_id.clone());
                recovered.push(run_id);
            }
        }
        Ok(recovered)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use async_trait::async_trait;
    use serde_json::json;
    use tokio::sync::Notify;

    use super::*;
    use crate::workflow::runtime::{
        ActivityAdapter, ActivityDescriptor, ActivityInvocation, ActivityOutcome, EffectPolicy,
        InMemoryWorkflowStore, NodeKey, NodeSpec, RetryPolicy, RunScope, ValueExpr, WorkflowPolicy,
        WorkflowRevisionId, WorkflowSpec,
    };

    struct EchoActivity;

    #[async_trait]
    impl ActivityAdapter for EchoActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.echo".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            Ok(ActivityOutcome::Completed {
                output: json!({ "echo": invocation.input }),
                artifacts: Vec::new(),
            })
        }
    }

    struct GateActivity {
        release_blocked: Arc<Notify>,
        dependent_started: Arc<Notify>,
    }

    struct RecoveryActivity {
        invokes: Arc<AtomicUsize>,
    }

    struct ConcurrencyActivity {
        current: Arc<AtomicUsize>,
        maximum: Arc<AtomicUsize>,
    }

    struct DelayedActivity {
        invokes: Arc<AtomicUsize>,
        delay: Duration,
        fail_first: bool,
    }

    struct ErrorActivity;

    #[async_trait]
    impl ActivityAdapter for ErrorActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.error".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, _invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            anyhow::bail!("adapter failed")
        }
    }

    #[async_trait]
    impl ActivityAdapter for DelayedActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.delayed".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, _invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            let invocation = self.invokes.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::time::sleep(self.delay).await;
            if self.fail_first && invocation == 1 {
                Ok(ActivityOutcome::Failed {
                    error: "retry me".to_string(),
                    retryable: true,
                })
            } else {
                Ok(ActivityOutcome::Completed {
                    output: json!("done"),
                    artifacts: Vec::new(),
                })
            }
        }
    }

    #[async_trait]
    impl ActivityAdapter for RecoveryActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.recovery".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, _invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            self.invokes.fetch_add(1, Ordering::SeqCst);
            Ok(ActivityOutcome::Completed {
                output: json!("recovered"),
                artifacts: Vec::new(),
            })
        }
    }

    #[async_trait]
    impl ActivityAdapter for ConcurrencyActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.concurrency".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, _invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(15)).await;
            self.current.fetch_sub(1, Ordering::SeqCst);
            Ok(ActivityOutcome::Completed {
                output: json!("done"),
                artifacts: Vec::new(),
            })
        }
    }

    #[async_trait]
    impl ActivityAdapter for GateActivity {
        fn descriptor(&self) -> ActivityDescriptor {
            ActivityDescriptor {
                kind: "test.gate".to_string(),
                version: "1".to_string(),
            }
        }

        async fn invoke(&self, invocation: ActivityInvocation) -> Result<ActivityOutcome> {
            match invocation
                .config
                .get("mode")
                .and_then(|value| value.as_str())
            {
                Some("blocked") => self.release_blocked.notified().await,
                Some("dependent") => self.dependent_started.notify_one(),
                _ => {}
            }
            Ok(ActivityOutcome::Completed {
                output: invocation.input,
                artifacts: Vec::new(),
            })
        }
    }

    fn echo_spec() -> WorkflowSpec {
        let mut inputs = BTreeMap::new();
        inputs.insert(
            "value".to_string(),
            ValueExpr::RunInput {
                pointer: "/value".to_string(),
            },
        );
        WorkflowSpec {
            schema_version: 1,
            nodes: vec![NodeSpec {
                key: NodeKey::from("echo"),
                kind: NodeKind::Activity {
                    kind: "test.echo".to_string(),
                    config: json!({}),
                },
                inputs,
                after: Vec::new(),
                retry: RetryPolicy::default(),
                label: String::new(),
                output_key: String::new(),
                when: None,
                timeout_ms: None,
                effect: EffectPolicy::ReadOnly,
                resources: Vec::new(),
            }],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("echo"),
                pointer: "/echo/value".to_string(),
            },
            policy: WorkflowPolicy::default(),
        }
    }

    #[tokio::test]
    async fn repeated_start_returns_same_completed_run() {
        let store = Arc::new(InMemoryWorkflowStore::default());
        let activities =
            ActivityRegistry::new([Arc::new(EchoActivity) as Arc<dyn ActivityAdapter>])
                .expect("activity registry");
        let runtime = DurableWorkflowRuntime::new(store, activities);
        let request = StartRun {
            request_id: "prompt-1/tool-1".to_string(),
            source: WorkflowSource::Inline(echo_spec()),
            input: json!({ "value": 42 }),
            scope: RunScope::default(),
        };

        let first = runtime.start(request.clone()).await.expect("first start");
        let second = runtime.start(request).await.expect("idempotent start");
        assert!(first.created);
        assert!(!second.created);
        assert_eq!(first.run_id, second.run_id);

        let observation = loop {
            let observation = runtime
                .observe(ObserveRun {
                    run_id: first.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if observation.snapshot.status.is_terminal() {
                break observation;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        assert_eq!(observation.snapshot.status, RunStatus::Succeeded);
        assert_eq!(observation.snapshot.output, json!(42));
        assert!(
            observation
                .events
                .iter()
                .any(|event| { matches!(event.kind, WorkflowEventKind::NodeCompleted { .. }) })
        );
    }

    #[tokio::test]
    async fn child_workflow_runs_pinned_revision_and_is_idempotent() {
        let store = Arc::new(InMemoryWorkflowStore::default());
        let revision_id = WorkflowRevisionId("child:r1".into());
        store
            .publish_revision(&revision_id, &echo_spec())
            .expect("publish child");
        let activities =
            ActivityRegistry::new([Arc::new(EchoActivity) as Arc<dyn ActivityAdapter>])
                .expect("activity registry");
        let runtime = DurableWorkflowRuntime::new(store, activities);
        let parent = WorkflowSpec {
            schema_version: 1,
            nodes: vec![NodeSpec {
                key: NodeKey::from("child"),
                kind: NodeKind::ChildWorkflow {
                    revision_id: revision_id.clone(),
                },
                inputs: BTreeMap::from([(
                    "value".into(),
                    ValueExpr::RunInput {
                        pointer: "/value".into(),
                    },
                )]),
                after: Vec::new(),
                retry: RetryPolicy::default(),
                label: String::new(),
                output_key: String::new(),
                when: None,
                timeout_ms: None,
                effect: EffectPolicy::ReadOnly,
                resources: Vec::new(),
            }],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("child"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy::default(),
        };
        let request = StartRun {
            request_id: "parent-with-child".into(),
            source: WorkflowSource::Inline(parent),
            input: json!({ "value": 42 }),
            scope: RunScope::default(),
        };
        let first = runtime.start(request.clone()).await.expect("first parent");
        let second = runtime.start(request).await.expect("same parent");
        assert_eq!(first.run_id, second.run_id);
        assert!(!second.created);
        loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: first.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe parent");
            if observed.snapshot.status.is_terminal() {
                assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
                assert_eq!(observed.snapshot.output, json!(42));
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn ready_dependent_does_not_wait_for_unrelated_slow_node() {
        let release_blocked = Arc::new(Notify::new());
        let dependent_started = Arc::new(Notify::new());
        let activities = ActivityRegistry::new([Arc::new(GateActivity {
            release_blocked: release_blocked.clone(),
            dependent_started: dependent_started.clone(),
        }) as Arc<dyn ActivityAdapter>])
        .expect("activity registry");
        let runtime =
            DurableWorkflowRuntime::new(Arc::new(InMemoryWorkflowStore::default()), activities);
        let activity = |key: &str, mode: &str, after: Vec<NodeKey>| NodeSpec {
            key: NodeKey::from(key),
            label: String::new(),
            kind: NodeKind::Activity {
                kind: "test.gate".to_string(),
                config: json!({ "mode": mode }),
            },
            inputs: BTreeMap::new(),
            after,
            output_key: String::new(),
            when: None,
            retry: RetryPolicy::default(),
            timeout_ms: None,
            effect: EffectPolicy::ReadOnly,
            resources: Vec::new(),
        };
        let spec = WorkflowSpec {
            schema_version: 1,
            nodes: vec![
                activity("fast", "fast", Vec::new()),
                activity("blocked", "blocked", Vec::new()),
                activity("dependent", "dependent", vec![NodeKey::from("fast")]),
            ],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("dependent"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy {
                max_concurrency: 2,
                ..WorkflowPolicy::default()
            },
        };

        runtime
            .start(StartRun {
                request_id: "event-driven".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start");

        let dependent_progressed =
            tokio::time::timeout(Duration::from_millis(150), dependent_started.notified()).await;
        release_blocked.notify_waiters();

        assert!(
            dependent_progressed.is_ok(),
            "dependent node should start before the unrelated blocked node completes"
        );
    }

    #[tokio::test]
    async fn recovery_retries_interrupted_read_only_attempt() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(InMemoryWorkflowStore::default());
        let activities = ActivityRegistry::new([Arc::new(RecoveryActivity {
            invokes: invokes.clone(),
        }) as Arc<dyn ActivityAdapter>])
        .expect("activity registry");
        let runtime = DurableWorkflowRuntime::new(store.clone(), activities);
        let mut spec = echo_spec();
        spec.nodes[0].kind = NodeKind::Activity {
            kind: "test.recovery".to_string(),
            config: json!({}),
        };
        spec.nodes[0].retry.max_attempts = 2;
        spec.result = ValueExpr::NodeOutput {
            node: NodeKey::from("echo"),
            pointer: String::new(),
        };
        let run_id = RunId("interrupted-read".to_string());
        store
            .create_or_get(CreateStoredRun {
                run: StoredRun {
                    run_id: run_id.clone(),
                    request_id: "interrupted-read-request".to_string(),
                    manifest: RunManifest {
                        program_hash: "frozen".to_string(),
                        program: spec,
                        adapter_versions: BTreeMap::new(),
                    },
                    input: json!({ "value": 1 }),
                    scope: RunScope::default(),
                },
            })
            .expect("create interrupted run");
        store
            .append(
                &run_id,
                0,
                vec![
                    WorkflowEventKind::RunStarted,
                    WorkflowEventKind::NodeScheduled {
                        node: NodeKey::from("echo"),
                        node_instance_id: "interrupted-read:echo".to_string(),
                        attempt_id: "interrupted-read:echo:1".to_string(),
                        attempt: 1,
                        effect_key: "interrupted-read-request:echo".to_string(),
                    },
                    WorkflowEventKind::AttemptStarted {
                        node: NodeKey::from("echo"),
                        attempt_id: "interrupted-read:echo:1".to_string(),
                    },
                ],
            )
            .expect("persist interrupted attempt");

        let recovered = runtime.recover().await.expect("recover runtime");
        assert_eq!(recovered, vec![run_id.clone()]);
        let observation = loop {
            let observation = runtime
                .observe(ObserveRun {
                    run_id: run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe recovery");
            if observation.snapshot.status.is_terminal() {
                break observation;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        assert_eq!(observation.snapshot.status, RunStatus::Succeeded);
        assert_eq!(observation.snapshot.output, json!("recovered"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn recovery_does_not_blindly_retry_interrupted_workspace_write() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(InMemoryWorkflowStore::default());
        let activities = ActivityRegistry::new([Arc::new(RecoveryActivity {
            invokes: invokes.clone(),
        }) as Arc<dyn ActivityAdapter>])
        .expect("activity registry");
        let runtime = DurableWorkflowRuntime::new(store.clone(), activities);
        let mut spec = echo_spec();
        spec.nodes[0].kind = NodeKind::Activity {
            kind: "test.recovery".to_string(),
            config: json!({}),
        };
        spec.nodes[0].effect = EffectPolicy::WorkspaceWrite;
        let run_id = RunId("interrupted-write".to_string());
        store
            .create_or_get(CreateStoredRun {
                run: StoredRun {
                    run_id: run_id.clone(),
                    request_id: "interrupted-write-request".to_string(),
                    manifest: RunManifest {
                        program_hash: "frozen".to_string(),
                        program: spec,
                        adapter_versions: BTreeMap::new(),
                    },
                    input: json!({ "value": 1 }),
                    scope: RunScope::default(),
                },
            })
            .expect("create interrupted run");
        store
            .append(
                &run_id,
                0,
                vec![
                    WorkflowEventKind::RunStarted,
                    WorkflowEventKind::NodeScheduled {
                        node: NodeKey::from("echo"),
                        node_instance_id: "interrupted-write:echo".to_string(),
                        attempt_id: "interrupted-write:echo:1".to_string(),
                        attempt: 1,
                        effect_key: "interrupted-write-request:echo".to_string(),
                    },
                    WorkflowEventKind::AttemptStarted {
                        node: NodeKey::from("echo"),
                        attempt_id: "interrupted-write:echo:1".to_string(),
                    },
                ],
            )
            .expect("persist interrupted attempt");

        runtime.recover().await.expect("recover runtime");
        let observation = runtime
            .observe(ObserveRun {
                run_id,
                after_sequence: None,
            })
            .await
            .expect("observe recovery");

        assert_eq!(observation.snapshot.status, RunStatus::NeedsAttention);
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn durable_signal_resumes_waiting_node_idempotently() {
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::default(),
        );
        let receipt = runtime
            .start(StartRun {
                request_id: "signal-run".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![NodeSpec {
                        key: NodeKey::from("approval"),
                        kind: NodeKind::WaitSignal {
                            name: "approve".to_string(),
                        },
                        inputs: BTreeMap::new(),
                        after: Vec::new(),
                        retry: RetryPolicy::default(),
                        label: String::new(),
                        output_key: String::new(),
                        when: None,
                        timeout_ms: None,
                        effect: EffectPolicy::Pure,
                        resources: Vec::new(),
                    }],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("approval"),
                        pointer: "/payload".to_string(),
                    },
                    policy: WorkflowPolicy::default(),
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start signal workflow");
        loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe wait");
            if observed.snapshot.status == RunStatus::Waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let first = runtime
            .command(
                &receipt.run_id,
                WorkflowCommand::Signal {
                    command_id: "approve-once".to_string(),
                    name: "approve".to_string(),
                    payload: json!({ "approved": true }),
                },
            )
            .await
            .expect("signal");
        let duplicate = runtime
            .command(
                &receipt.run_id,
                WorkflowCommand::Signal {
                    command_id: "approve-once".to_string(),
                    name: "approve".to_string(),
                    payload: json!({ "approved": false }),
                },
            )
            .await
            .expect("duplicate signal");
        assert!(first.accepted);
        assert!(!duplicate.accepted);

        let observed = loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe completion");
            if observed.snapshot.status.is_terminal() {
                break observed;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert_eq!(observed.snapshot.output, json!({ "approved": true }));
    }

    #[tokio::test]
    async fn timer_records_schedule_and_fire_events() {
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::default(),
        );
        let receipt = runtime
            .start(StartRun {
                request_id: "timer-run".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![NodeSpec {
                        key: NodeKey::from("timer"),
                        kind: NodeKind::Timer { delay_ms: 5 },
                        inputs: BTreeMap::new(),
                        after: Vec::new(),
                        retry: RetryPolicy::default(),
                        label: String::new(),
                        output_key: String::new(),
                        when: None,
                        timeout_ms: None,
                        effect: EffectPolicy::Pure,
                        resources: Vec::new(),
                    }],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("timer"),
                        pointer: String::new(),
                    },
                    policy: WorkflowPolicy::default(),
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start timer");
        let observed = loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe timer");
            if observed.snapshot.status.is_terminal() {
                break observed;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert!(
            observed
                .events
                .iter()
                .any(|event| matches!(event.kind, WorkflowEventKind::TimerScheduled { .. }))
        );
        assert!(
            observed
                .events
                .iter()
                .any(|event| matches!(event.kind, WorkflowEventKind::TimerFired { .. }))
        );
    }

    #[tokio::test]
    async fn exclusive_resource_claims_serialize_independent_nodes() {
        let current = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::new([Arc::new(ConcurrencyActivity {
                current: current.clone(),
                maximum: maximum.clone(),
            }) as Arc<dyn ActivityAdapter>])
            .expect("activities"),
        );
        let node = |key: &str| NodeSpec {
            key: NodeKey::from(key),
            label: String::new(),
            kind: NodeKind::Activity {
                kind: "test.concurrency".to_string(),
                config: json!({}),
            },
            inputs: BTreeMap::new(),
            after: Vec::new(),
            output_key: String::new(),
            when: None,
            retry: RetryPolicy::default(),
            timeout_ms: None,
            effect: EffectPolicy::WorkspaceWrite,
            resources: vec![super::super::model::ResourceClaim {
                resource: "workspace".to_string(),
                exclusive: true,
            }],
        };
        let receipt = runtime
            .start(StartRun {
                request_id: "exclusive-resources".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![node("one"), node("two")],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("two"),
                        pointer: String::new(),
                    },
                    policy: WorkflowPolicy {
                        max_concurrency: 2,
                        ..WorkflowPolicy::default()
                    },
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start");
        loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if observed.snapshot.status.is_terminal() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn waiting_node_does_not_cancel_unrelated_running_activity() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::new([Arc::new(DelayedActivity {
                invokes: invokes.clone(),
                delay: Duration::from_millis(25),
                fail_first: false,
            }) as Arc<dyn ActivityAdapter>])
            .expect("activities"),
        );
        let receipt = runtime
            .start(StartRun {
                request_id: "wait-with-active".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![
                        NodeSpec {
                            key: NodeKey::from("approval"),
                            kind: NodeKind::WaitSignal {
                                name: "approve".to_string(),
                            },
                            inputs: BTreeMap::new(),
                            after: Vec::new(),
                            retry: RetryPolicy::default(),
                            label: String::new(),
                            output_key: String::new(),
                            when: None,
                            timeout_ms: None,
                            effect: EffectPolicy::Pure,
                            resources: Vec::new(),
                        },
                        NodeSpec {
                            key: NodeKey::from("work"),
                            kind: NodeKind::Activity {
                                kind: "test.delayed".to_string(),
                                config: json!({}),
                            },
                            inputs: BTreeMap::new(),
                            after: Vec::new(),
                            retry: RetryPolicy::default(),
                            label: String::new(),
                            output_key: String::new(),
                            when: None,
                            timeout_ms: None,
                            effect: EffectPolicy::ReadOnly,
                            resources: Vec::new(),
                        },
                    ],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("work"),
                        pointer: String::new(),
                    },
                    policy: WorkflowPolicy {
                        max_concurrency: 2,
                        ..WorkflowPolicy::default()
                    },
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start");

        tokio::time::sleep(Duration::from_millis(75)).await;
        let observed = runtime
            .observe(ObserveRun {
                run_id: receipt.run_id,
                after_sequence: None,
            })
            .await
            .expect("observe");
        assert_eq!(observed.snapshot.status, RunStatus::Waiting);
        assert_eq!(
            observed.snapshot.nodes[&NodeKey::from("work")].status,
            NodeStatus::Succeeded
        );
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retry_backoff_is_persisted_and_honored() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::new([Arc::new(DelayedActivity {
                invokes: invokes.clone(),
                delay: Duration::ZERO,
                fail_first: true,
            }) as Arc<dyn ActivityAdapter>])
            .expect("activities"),
        );
        let mut spec = echo_spec();
        spec.nodes[0].kind = NodeKind::Activity {
            kind: "test.delayed".to_string(),
            config: json!({}),
        };
        spec.nodes[0].retry = RetryPolicy {
            max_attempts: 2,
            backoff_ms: 50,
        };
        spec.result = ValueExpr::NodeOutput {
            node: NodeKey::from("echo"),
            pointer: String::new(),
        };
        let started = std::time::Instant::now();
        let receipt = runtime
            .start(StartRun {
                request_id: "retry-backoff".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({ "value": 1 }),
                scope: RunScope::default(),
            })
            .await
            .expect("start");
        let observed = loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if observed.snapshot.status.is_terminal() {
                break observed;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert!(started.elapsed() >= Duration::from_millis(40));
        assert_eq!(invokes.load(Ordering::SeqCst), 2);
        assert!(observed.events.iter().any(|event| matches!(
            &event.kind,
            WorkflowEventKind::RetryScheduled { retry_at, .. } if !retry_at.is_empty()
        )));
    }

    #[tokio::test]
    async fn recovery_respects_max_attempts() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(InMemoryWorkflowStore::default());
        let runtime = DurableWorkflowRuntime::new(
            store.clone(),
            ActivityRegistry::new([Arc::new(RecoveryActivity {
                invokes: invokes.clone(),
            }) as Arc<dyn ActivityAdapter>])
            .expect("activities"),
        );
        let mut spec = echo_spec();
        spec.nodes[0].kind = NodeKind::Activity {
            kind: "test.recovery".to_string(),
            config: json!({}),
        };
        spec.nodes[0].retry.max_attempts = 1;
        let run_id = RunId("interrupted-at-limit".to_string());
        store
            .create_or_get(CreateStoredRun {
                run: StoredRun {
                    run_id: run_id.clone(),
                    request_id: "interrupted-at-limit-request".to_string(),
                    manifest: RunManifest {
                        program_hash: "frozen".to_string(),
                        program: spec,
                        adapter_versions: BTreeMap::new(),
                    },
                    input: json!({ "value": 1 }),
                    scope: RunScope::default(),
                },
            })
            .expect("create");
        store
            .append(
                &run_id,
                0,
                vec![
                    WorkflowEventKind::RunStarted,
                    WorkflowEventKind::NodeScheduled {
                        node: NodeKey::from("echo"),
                        node_instance_id: "interrupted-at-limit:echo".to_string(),
                        attempt_id: "interrupted-at-limit:echo:1".to_string(),
                        attempt: 1,
                        effect_key: "interrupted-at-limit-request:echo".to_string(),
                    },
                    WorkflowEventKind::AttemptStarted {
                        node: NodeKey::from("echo"),
                        attempt_id: "interrupted-at-limit:echo:1".to_string(),
                    },
                ],
            )
            .expect("seed");

        runtime.recover().await.expect("recover");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let observed = runtime
            .observe(ObserveRun {
                run_id,
                after_sequence: None,
            })
            .await
            .expect("observe");
        assert_eq!(observed.snapshot.status, RunStatus::Failed);
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cancelling_timer_stops_driver_promptly() {
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::default(),
        );
        let receipt = runtime
            .start(StartRun {
                request_id: "cancel-timer".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![NodeSpec {
                        key: NodeKey::from("timer"),
                        kind: NodeKind::Timer { delay_ms: 5_000 },
                        inputs: BTreeMap::new(),
                        after: Vec::new(),
                        retry: RetryPolicy::default(),
                        label: String::new(),
                        output_key: String::new(),
                        when: None,
                        timeout_ms: None,
                        effect: EffectPolicy::Pure,
                        resources: Vec::new(),
                    }],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("timer"),
                        pointer: String::new(),
                    },
                    policy: WorkflowPolicy::default(),
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start");
        tokio::time::sleep(Duration::from_millis(10)).await;
        runtime
            .command(
                &receipt.run_id,
                WorkflowCommand::Cancel {
                    command_id: "cancel-timer-once".to_string(),
                    reason: "test".to_string(),
                },
            )
            .await
            .expect("cancel");
        tokio::time::timeout(Duration::from_millis(100), async {
            loop {
                if !runtime.inner.active.lock().contains_key(&receipt.run_id) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("driver should stop after cancellation");
    }

    #[tokio::test]
    async fn signal_received_before_wait_node_is_consumed() {
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::default(),
        );
        let receipt = runtime
            .start(StartRun {
                request_id: "early-signal".to_string(),
                source: WorkflowSource::Inline(WorkflowSpec {
                    schema_version: 1,
                    nodes: vec![
                        NodeSpec {
                            key: NodeKey::from("delay"),
                            kind: NodeKind::Timer { delay_ms: 30 },
                            inputs: BTreeMap::new(),
                            after: Vec::new(),
                            retry: RetryPolicy::default(),
                            label: String::new(),
                            output_key: String::new(),
                            when: None,
                            timeout_ms: None,
                            effect: EffectPolicy::Pure,
                            resources: Vec::new(),
                        },
                        NodeSpec {
                            key: NodeKey::from("approval"),
                            kind: NodeKind::WaitSignal {
                                name: "approve".to_string(),
                            },
                            inputs: BTreeMap::new(),
                            after: vec![NodeKey::from("delay")],
                            retry: RetryPolicy::default(),
                            label: String::new(),
                            output_key: String::new(),
                            when: None,
                            timeout_ms: None,
                            effect: EffectPolicy::Pure,
                            resources: Vec::new(),
                        },
                    ],
                    result: ValueExpr::NodeOutput {
                        node: NodeKey::from("approval"),
                        pointer: "/payload".to_string(),
                    },
                    policy: WorkflowPolicy::default(),
                }),
                input: json!({}),
                scope: RunScope::default(),
            })
            .await
            .expect("start");
        runtime
            .command(
                &receipt.run_id,
                WorkflowCommand::Signal {
                    command_id: "early-approve".to_string(),
                    name: "approve".to_string(),
                    payload: json!({ "approved": true }),
                },
            )
            .await
            .expect("signal");

        let observed = tokio::time::timeout(Duration::from_millis(250), async {
            loop {
                let observed = runtime
                    .observe(ObserveRun {
                        run_id: receipt.run_id.clone(),
                        after_sequence: None,
                    })
                    .await
                    .expect("observe");
                if observed.snapshot.status.is_terminal() {
                    break observed;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("early signal should not be lost");
        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert_eq!(observed.snapshot.output, json!({ "approved": true }));
        assert!(observed.events.iter().any(|event| matches!(
            &event.kind,
            WorkflowEventKind::SignalConsumed { command_id, .. }
                if command_id == "early-approve"
        )));
    }

    #[tokio::test]
    async fn adapter_error_is_recorded_as_node_failure() {
        let runtime = DurableWorkflowRuntime::new(
            Arc::new(InMemoryWorkflowStore::default()),
            ActivityRegistry::new([Arc::new(ErrorActivity) as Arc<dyn ActivityAdapter>])
                .expect("activities"),
        );
        let mut spec = echo_spec();
        spec.nodes[0].kind = NodeKind::Activity {
            kind: "test.error".to_string(),
            config: json!({}),
        };
        let receipt = runtime
            .start(StartRun {
                request_id: "adapter-error".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({ "value": 1 }),
                scope: RunScope::default(),
            })
            .await
            .expect("start");
        let observed = loop {
            let observed = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if observed.snapshot.status.is_terminal() {
                break observed;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(observed.snapshot.status, RunStatus::Failed);
        assert_eq!(
            observed.snapshot.nodes[&NodeKey::from("echo")].status,
            NodeStatus::Failed
        );
        assert!(observed.events.iter().any(|event| matches!(
            &event.kind,
            WorkflowEventKind::NodeFailed { error, .. } if error.contains("adapter failed")
        )));
    }

    #[tokio::test]
    async fn router_skips_unchosen_branch_and_join_converges() {
        let activities =
            ActivityRegistry::new([Arc::new(EchoActivity) as Arc<dyn ActivityAdapter>])
                .expect("activities");
        let observed_events = Arc::new(AtomicUsize::new(0));
        let counter = observed_events.clone();
        let runtime = DurableWorkflowRuntime::new_with_listener(
            Arc::new(InMemoryWorkflowStore::default()),
            activities,
            Some(Arc::new(move |_snap, events| {
                counter.fetch_add(events.len(), Ordering::SeqCst);
            })),
        );

        let spec = WorkflowSpec {
            schema_version: 1,
            nodes: vec![
                NodeSpec {
                    key: NodeKey::from("router"),
                    label: "Router".to_string(),
                    kind: NodeKind::Choice {
                        config: json!({
                            "rules": [{
                                "field": "approved",
                                "op": "==",
                                "value": "true",
                                "targets": ["branch_ok"]
                            }],
                            "default": ["branch_no"]
                        }),
                    },
                    inputs: BTreeMap::from([(
                        "value".to_string(),
                        ValueExpr::RunInput {
                            pointer: String::new(),
                        },
                    )]),
                    after: Vec::new(),
                    output_key: String::new(),
                    when: None,
                    retry: RetryPolicy::default(),
                    timeout_ms: None,
                    effect: EffectPolicy::Pure,
                    resources: Vec::new(),
                },
                NodeSpec {
                    key: NodeKey::from("branch_ok"),
                    label: "OK Branch".to_string(),
                    kind: NodeKind::Activity {
                        kind: "test.echo".to_string(),
                        config: json!({}),
                    },
                    inputs: BTreeMap::from([(
                        "msg".to_string(),
                        ValueExpr::Literal {
                            value: json!("approved path"),
                        },
                    )]),
                    after: vec![NodeKey::from("router")],
                    output_key: "branch_result".to_string(),
                    when: Some(super::super::model::BranchGuard {
                        router: NodeKey::from("router"),
                        branch: "branch_ok".to_string(),
                    }),
                    retry: RetryPolicy::default(),
                    timeout_ms: None,
                    effect: EffectPolicy::ReadOnly,
                    resources: Vec::new(),
                },
                NodeSpec {
                    key: NodeKey::from("branch_no"),
                    label: "Reject Branch".to_string(),
                    kind: NodeKind::Activity {
                        kind: "test.echo".to_string(),
                        config: json!({}),
                    },
                    inputs: BTreeMap::from([(
                        "msg".to_string(),
                        ValueExpr::Literal {
                            value: json!("rejected path"),
                        },
                    )]),
                    after: vec![NodeKey::from("router")],
                    output_key: "branch_result".to_string(),
                    when: Some(super::super::model::BranchGuard {
                        router: NodeKey::from("router"),
                        branch: "branch_no".to_string(),
                    }),
                    retry: RetryPolicy::default(),
                    timeout_ms: None,
                    effect: EffectPolicy::ReadOnly,
                    resources: Vec::new(),
                },
                NodeSpec {
                    key: NodeKey::from("join"),
                    label: "Join".to_string(),
                    kind: NodeKind::Output,
                    inputs: BTreeMap::from([(
                        "value".to_string(),
                        ValueExpr::Template {
                            template: "Final: {{branch_result.echo.msg}}".to_string(),
                        },
                    )]),
                    after: vec![NodeKey::from("branch_ok"), NodeKey::from("branch_no")],
                    output_key: "final_summary".to_string(),
                    when: None,
                    retry: RetryPolicy::default(),
                    timeout_ms: None,
                    effect: EffectPolicy::Pure,
                    resources: Vec::new(),
                },
            ],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("join"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy::default(),
        };

        let receipt = runtime
            .start(StartRun {
                request_id: "router-branch-test".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({ "approved": true }),
                scope: RunScope::default(),
            })
            .await
            .expect("start");

        let observed = loop {
            let obs = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if obs.snapshot.status.is_terminal() {
                break obs;
            }
            tokio::task::yield_now().await;
        };

        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert_eq!(
            observed.snapshot.nodes[&NodeKey::from("branch_ok")].status,
            NodeStatus::Succeeded
        );
        assert_eq!(
            observed.snapshot.nodes[&NodeKey::from("branch_no")].status,
            NodeStatus::Skipped
        );
        assert_eq!(observed.snapshot.output, json!("Final: approved path"));
        assert_eq!(
            observed.snapshot.state.get("final_summary"),
            Some(&json!("Final: approved path"))
        );
        assert!(observed_events.load(Ordering::SeqCst) > 0);
    }

    #[tokio::test]
    async fn loop_node_iterates_and_exits_early_on_exit_marker() {
        struct LoopEchoActivity;

        #[async_trait]
        impl ActivityAdapter for LoopEchoActivity {
            fn descriptor(&self) -> ActivityDescriptor {
                ActivityDescriptor {
                    kind: "test.loop_step".to_string(),
                    version: "1".to_string(),
                }
            }

            async fn invoke(&self, invocation: ActivityInvocation) -> Result<ActivityOutcome> {
                let iter = invocation
                    .input
                    .get("iter")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let text = if iter >= 2 {
                    format!("Refined round {iter} EXIT_LOOP")
                } else {
                    format!("Draft round {iter}")
                };
                Ok(ActivityOutcome::Completed {
                    output: json!(text),
                    artifacts: Vec::new(),
                })
            }
        }

        let activities =
            ActivityRegistry::new([Arc::new(LoopEchoActivity) as Arc<dyn ActivityAdapter>])
                .expect("activities");
        let runtime =
            DurableWorkflowRuntime::new(Arc::new(InMemoryWorkflowStore::default()), activities);

        let body = WorkflowSpec {
            schema_version: 1,
            nodes: vec![NodeSpec {
                key: NodeKey::from("step"),
                label: "Step".to_string(),
                kind: NodeKind::Activity {
                    kind: "test.loop_step".to_string(),
                    config: json!({}),
                },
                inputs: BTreeMap::from([(
                    "iter".to_string(),
                    ValueExpr::RunInput {
                        pointer: "/iteration".to_string(),
                    },
                )]),
                after: Vec::new(),
                output_key: "draft".to_string(),
                when: None,
                retry: RetryPolicy::default(),
                timeout_ms: None,
                effect: EffectPolicy::ReadOnly,
                resources: Vec::new(),
            }],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("step"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy::default(),
        };

        let spec = WorkflowSpec {
            schema_version: 1,
            nodes: vec![NodeSpec {
                key: NodeKey::from("refine"),
                label: "Refine Loop".to_string(),
                kind: NodeKind::Loop {
                    body: Box::new(body),
                    max_iterations: 5,
                    exit_field: String::new(),
                    exit_value: String::new(),
                },
                inputs: BTreeMap::new(),
                after: Vec::new(),
                output_key: "refined".to_string(),
                when: None,
                retry: RetryPolicy::default(),
                timeout_ms: None,
                effect: EffectPolicy::ReadOnly,
                resources: Vec::new(),
            }],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("refine"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy::default(),
        };

        let receipt = runtime
            .start(StartRun {
                request_id: "loop-early-exit".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({ "task": "write essay" }),
                scope: RunScope::default(),
            })
            .await
            .expect("start");

        let observed = loop {
            let obs = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if obs.snapshot.status.is_terminal() {
                break obs;
            }
            tokio::task::yield_now().await;
        };

        assert_eq!(observed.snapshot.status, RunStatus::Succeeded);
        assert_eq!(observed.snapshot.output["iterations"], json!(2));
        assert_eq!(observed.snapshot.output["exited_early"], json!(true));
        assert_eq!(
            observed.snapshot.output["output"],
            json!("Refined round 2 EXIT_LOOP")
        );
    }

    #[tokio::test]
    async fn benchmark_60_node_sqlite_dag_and_cached_observe() {
        use crate::memory::storage::Storage;
        use crate::workflow::runtime::SqliteWorkflowStore;
        use std::time::Instant;

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("bench.db");
        let storage = Storage::new(db_path.to_str().expect("utf8 path")).expect("open storage");
        let store = Arc::new(SqliteWorkflowStore::new(storage).expect("sqlite workflow store"));
        let activities =
            ActivityRegistry::new([Arc::new(EchoActivity) as Arc<dyn ActivityAdapter>])
                .expect("activity registry");
        let runtime = DurableWorkflowRuntime::new(store.clone(), activities);

        // Build a 60-node multi-wave DAG: 4 waves x 15 parallel nodes with join barriers
        let mut nodes = Vec::with_capacity(60);
        let mut prev_wave: Vec<NodeKey> = Vec::new();
        for wave in 0..4 {
            let mut cur_wave = Vec::with_capacity(15);
            for branch in 0..15 {
                let key = NodeKey(format!("w{wave}_n{branch}"));
                let mut inputs = BTreeMap::new();
                inputs.insert(
                    "value".to_string(),
                    ValueExpr::Literal {
                        value: json!({ "wave": wave, "branch": branch }),
                    },
                );
                nodes.push(NodeSpec {
                    key: key.clone(),
                    label: format!("Wave {wave} Node {branch}"),
                    kind: NodeKind::Activity {
                        kind: "test.echo".to_string(),
                        config: json!({}),
                    },
                    inputs,
                    after: if prev_wave.is_empty() {
                        Vec::new()
                    } else {
                        // Each node joins on its corresponding node + neighbor in previous wave
                        vec![
                            prev_wave[branch].clone(),
                            prev_wave[(branch + 1) % 15].clone(),
                        ]
                    },
                    output_key: format!("out_{wave}_{branch}"),
                    when: None,
                    retry: RetryPolicy::default(),
                    timeout_ms: None,
                    effect: EffectPolicy::ReadOnly,
                    resources: Vec::new(),
                });
                cur_wave.push(key);
            }
            prev_wave = cur_wave;
        }
        let spec = WorkflowSpec {
            schema_version: 1,
            nodes,
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("w3_n14"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy {
                max_concurrency: 16,
                on_failure: super::super::model::FailurePolicy::Abort,
            },
        };

        let start_t = Instant::now();
        let receipt = runtime
            .start(StartRun {
                request_id: "bench-60-node-dag".to_string(),
                source: WorkflowSource::Inline(spec),
                input: json!({ "task": "benchmark" }),
                scope: RunScope::default(),
            })
            .await
            .expect("start bench run");

        let notifier = runtime.run_notifier(&receipt.run_id);
        let final_obs = loop {
            let obs = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: None,
                })
                .await
                .expect("observe");
            if obs.snapshot.status.is_terminal() {
                break obs;
            }
            notifier.notified().await;
        };
        let e2e = start_t.elapsed();
        assert_eq!(final_obs.snapshot.status, RunStatus::Succeeded);
        assert_eq!(final_obs.snapshot.nodes.len(), 60);
        assert!(final_obs.snapshot.state.contains_key("out_3_14"));

        // Interleave 200x cached observe(after_sequence) vs cold SQLite load + history + full replay
        let last_seq = final_obs.snapshot.last_sequence;
        let mut cached_elapsed = std::time::Duration::ZERO;
        let mut cold_elapsed = std::time::Duration::ZERO;
        for _ in 0..200 {
            let t = Instant::now();
            let obs = runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: Some(last_seq.saturating_sub(1)),
                })
                .await
                .expect("cached observe");
            cached_elapsed += t.elapsed();
            assert_eq!(obs.events.len(), 1);

            let t = Instant::now();
            let run = store.load(&receipt.run_id).expect("cold load");
            let hist = store.history(&receipt.run_id, None).expect("cold hist");
            let snap = replay(&run, &hist).expect("cold replay");
            cold_elapsed += t.elapsed();
            assert_eq!(snap.last_sequence, last_seq);
        }

        // Compare incremental apply_events_with_index (O(E)) vs full replay per step (old O(E^2))
        let stored_run = store.load(&receipt.run_id).expect("load stored run");
        let full_history = store.history(&receipt.run_id, None).expect("load history");
        let node_index: HashMap<NodeKey, usize> = stored_run
            .manifest
            .program
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.key.clone(), i))
            .collect();
        let inc_t = Instant::now();
        let mut inc_snap = init_snapshot(&stored_run);
        for ev in &full_history {
            apply_events_with_index(
                &stored_run,
                Some(&node_index),
                &mut inc_snap,
                std::slice::from_ref(ev),
            )
            .expect("apply single");
        }
        let inc_elapsed = inc_t.elapsed();

        let quad_t = Instant::now();
        for end in 1..=full_history.len() {
            let _ = replay(&stored_run, &full_history[..end]).expect("quad replay");
        }
        let quad_elapsed = quad_t.elapsed();

        let observe_speedup = cold_elapsed.as_secs_f64() / cached_elapsed.as_secs_f64().max(1e-9);
        let reducer_speedup = quad_elapsed.as_secs_f64() / inc_elapsed.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF-ENGINE] 60-node SQLite DAG e2e={:.2}ms ({:.0} nodes/s) | observe(200x): cached={:.2}ms vs cold={:.2}ms ({:.1}x faster) | reducer({} events): incremental={:.2}ms vs O(E^2)={:.2}ms ({:.1}x faster)",
            e2e.as_secs_f64() * 1000.0,
            60.0 / e2e.as_secs_f64().max(1e-6),
            cached_elapsed.as_secs_f64() * 1000.0,
            cold_elapsed.as_secs_f64() * 1000.0,
            observe_speedup,
            full_history.len(),
            inc_elapsed.as_secs_f64() * 1000.0,
            quad_elapsed.as_secs_f64() * 1000.0,
            reducer_speedup,
        );
        assert!(
            observe_speedup > 5.0,
            "expected cached observe to be >5x faster than cold SQLite reload+replay, got {observe_speedup:.1}x"
        );
        assert!(
            reducer_speedup > 10.0,
            "expected incremental reducer to be >10x faster than O(E^2) full replay, got {reducer_speedup:.1}x"
        );
    }
}
