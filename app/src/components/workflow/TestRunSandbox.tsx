import { memo, useMemo, useState } from 'react';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import SquareIcon from 'lucide-react/dist/esm/icons/square.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle.mjs';
import XCircleIcon from 'lucide-react/dist/esm/icons/x-circle.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader-2.mjs';
import PauseCircleIcon from 'lucide-react/dist/esm/icons/pause-circle.mjs';
import ShieldAlertIcon from 'lucide-react/dist/esm/icons/shield-alert.mjs';
import { useAppSelector } from '../../hooks/useAppDispatch';
import { useWorkflowNodeStream } from '../../features/workflow/workflowStreamStore';
import type { DraftStep } from '../../features/workflow/types';

interface ProjectOption {
  id: string;
  name: string;
  path: string;
}

interface TestRunSandboxProps {
  steps: DraftStep[];
  isActive: boolean;
  onSelectNode: (key: string) => void;
  projects: ProjectOption[];
  selectedProjectId: string;
  onChangeProjectId: (projectId: string) => void;
  testPrompt: string;
  onChangeTestPrompt: (value: string) => void;
  onRun: () => void;
  onStop: () => void;
  onSendApproval: (
    runId: string,
    signalName: string,
    approved: boolean,
    feedback: string,
  ) => void;
  onResolveToolApproval: (
    promptId: string,
    choice: 'allow_once' | 'allow_session' | 'deny',
  ) => void;
}

/**
 * Isolated leaf subscriber for 30-60fps LLM streaming chunks via external
 * `workflowStreamStore` (`useSyncExternalStore`) — zero Redux churn.
 */
const FocusedNodeStream = memo(function FocusedNodeStream({
  nodeKey,
  isActive,
}: {
  nodeKey: string;
  isActive: boolean;
}) {
  const stream = useWorkflowNodeStream(nodeKey, isActive);
  if (stream.length === 0) return null;

  return (
    <div className="wf-stream-log">
      {stream.map((item) => (
        <div
          key={item.id}
          className={`wf-stream-item ${item.kind} ${item.is_error ? 'error' : ''}`}
        >
          {item.kind === 'tool_start' && <strong>⚙ {item.tool_name}</strong>}
          {item.kind === 'tool_end' && <strong>✓ {item.tool_name}</strong>}
          {item.kind === 'thinking' && (
            <strong style={{ display: 'block', fontSize: 10 }}>Thinking</strong>
          )}
          <div>{item.content}</div>
        </div>
      ))}
    </div>
  );
});

function unwrapOutputForDisplay(output: unknown): string {
  if (output == null) return '';
  if (typeof output === 'string') return output;
  if (typeof output === 'object') {
    const obj = output as Record<string, unknown>;
    if (obj.schema === 'agent.handoff@1') {
      const data = obj.data as Record<string, unknown> | undefined;
      if (data?.parsed && data.parsed !== null) {
        return JSON.stringify(data.parsed, null, 2);
      }
      if (typeof obj.summary === 'string') return obj.summary;
    }
    if ('output' in obj && typeof obj.output === 'string' && 'iterations' in obj) {
      return obj.output;
    }
  }
  return JSON.stringify(output, null, 2);
}

export const TestRunSandbox = memo(function TestRunSandbox({
  steps,
  isActive,
  onSelectNode,
  projects,
  selectedProjectId,
  onChangeProjectId,
  testPrompt,
  onChangeTestPrompt,
  onRun,
  onStop,
  onSendApproval,
  onResolveToolApproval,
}: TestRunSandboxProps) {
  const selectedNodeId = useAppSelector((s) => s.workflow.selectedNodeId);
  const isExecuting = useAppSelector((s) => s.workflow.isExecuting);
  const runSnapshot = useAppSelector((s) => s.workflow.runSnapshot);
  const pendingToolApprovals = useAppSelector((s) => s.workflow.pendingToolApprovals);
  const [approvalFeedback, setApprovalFeedback] = useState<Record<string, string>>({});

  const stepLabels = useMemo(
    () => new Map(steps.map((s) => [s.key, s.label || s.key])),
    [steps],
  );

  const waitingNodes = useMemo(() => {
    if (!runSnapshot) return [];
    return Object.entries(runSnapshot.nodes)
      .filter(([, snap]) => snap.status === 'waiting' && snap.waiting_signal)
      .map(([key, snap]) => ({
        key,
        label: stepLabels.get(key) ?? key,
        signal: snap.waiting_signal,
        prompt: snap.waiting_prompt || 'Approve continuing this workflow?',
        step: steps.find((s) => s.key === key),
      }));
  }, [runSnapshot, stepLabels, steps]);

  const focusedNodeKey = useMemo(() => {
    if (!runSnapshot) return selectedNodeId;
    if (selectedNodeId && runSnapshot.nodes[selectedNodeId]) return selectedNodeId;
    const active = Object.entries(runSnapshot.nodes).find(
      ([, n]) => n.status === 'running' || n.status === 'waiting' || n.status === 'failed',
    );
    if (active) return active[0];
    const keys = Object.keys(runSnapshot.nodes);
    return keys[keys.length - 1] ?? null;
  }, [runSnapshot, selectedNodeId]);

  const focusedNode =
    runSnapshot && focusedNodeKey ? runSnapshot.nodes[focusedNodeKey] : null;

  const totals = useMemo(() => {
    if (!runSnapshot) return { tokens: 0, latencyMs: 0 };
    let tokens = 0;
    let latencyMs = 0;
    for (const snap of Object.values(runSnapshot.nodes)) {
      tokens += (snap.metrics?.token_input ?? 0) + (snap.metrics?.token_output ?? 0);
      latencyMs += snap.metrics?.latency_ms ?? 0;
    }
    return { tokens, latencyMs };
  }, [runSnapshot]);

  const finalOutputText = useMemo(
    () => (runSnapshot ? unwrapOutputForDisplay(runSnapshot.output) : ''),
    [runSnapshot],
  );
  const focusedOutputText = useMemo(
    () => (focusedNode?.output != null ? unwrapOutputForDisplay(focusedNode.output) : ''),
    [focusedNode?.output],
  );
  const [stateOpen, setStateOpen] = useState(false);
  const serializedRunState = useMemo(
    () => (stateOpen && runSnapshot?.state ? JSON.stringify(runSnapshot.state, null, 2) : ''),
    [stateOpen, runSnapshot?.state],
  );

  return (
    <div className="wf-panel-inner">
      {/* ── Input & Launch Box (ADK Live Test Sandbox) ── */}
      <div className="wf-subcard">
        <div className="wf-field">
          <label className="wf-label" htmlFor="wf-test-prompt">
            Test Input (mapped to {'{{input}}'})
          </label>
          <textarea
            id="wf-test-prompt"
            className="wf-textarea"
            style={{ minHeight: 74 }}
            placeholder="Describe a real task or paste test input for this workflow..."
            value={testPrompt}
            onChange={(e) => onChangeTestPrompt(e.target.value)}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !isExecuting) {
                e.preventDefault();
                onRun();
              }
            }}
          />
        </div>

        <div className="wf-field">
          <label className="wf-label" htmlFor="wf-test-workspace">
            Execution Workspace
          </label>
          <select
            id="wf-test-workspace"
            className="wf-select"
            value={selectedProjectId}
            onChange={(e) => onChangeProjectId(e.target.value)}
          >
            <option value="">No project workspace (general mode)</option>
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name} — {p.path}
              </option>
            ))}
          </select>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {!isExecuting ? (
            <button
              type="button"
              className="wf-toolbar-btn run"
              style={{ flex: 1, justifyContent: 'center' }}
              onClick={onRun}
            >
              <PlayIcon size={13} fill="currentColor" aria-hidden="true" />
              Run Test (⌘↵)
            </button>
          ) : (
            <button
              type="button"
              className="wf-toolbar-btn stop"
              style={{ flex: 1, justifyContent: 'center' }}
              onClick={onStop}
            >
              <SquareIcon size={13} fill="currentColor" aria-hidden="true" />
              Stop Run
            </button>
          )}
        </div>
      </div>

      {/* ── Inline Tool Permission Requests ── */}
      {pendingToolApprovals.map((req) => (
        <div key={req.prompt_id} className="wf-approval-card">
          <div className="wf-approval-title">
            <ShieldAlertIcon size={14} aria-hidden="true" />
            Tool Permission · {stepLabels.get(req.node_key) ?? req.node_key}
          </div>
          <div className="wf-help" style={{ color: 'var(--text-primary)' }}>
            Tool: <code>{req.tool_name}</code> ({req.danger_level})
          </div>
          {req.explanation && (
            <div className="wf-approval-prompt">{req.explanation}</div>
          )}
          <pre className="wf-output-pre" style={{ maxHeight: 110 }}>
            {JSON.stringify(req.tool_input, null, 2)}
          </pre>
          <div className="wf-approval-actions">
            <button
              type="button"
              className="wf-toolbar-btn run"
              onClick={() => onResolveToolApproval(req.prompt_id, 'allow_once')}
            >
              Allow Once
            </button>
            <button
              type="button"
              className="wf-toolbar-btn"
              onClick={() => onResolveToolApproval(req.prompt_id, 'allow_session')}
            >
              Allow Session
            </button>
            <button
              type="button"
              className="wf-toolbar-btn stop"
              onClick={() => onResolveToolApproval(req.prompt_id, 'deny')}
            >
              Deny
            </button>
          </div>
        </div>
      ))}

      {/* ── Inline Human Approval Gate Cards ── */}
      {runSnapshot &&
        waitingNodes.map((gate) => {
          const approveLabel = String(
            gate.step?.config?.approve_label ?? 'Approve & Continue',
          );
          const rejectLabel = String(gate.step?.config?.reject_label ?? 'Reject');
          const feedback = approvalFeedback[gate.key] ?? '';
          return (
            <div key={gate.key} className="wf-approval-card">
              <div className="wf-approval-title">
                <PauseCircleIcon size={14} aria-hidden="true" />
                Approval Required · {gate.label}
              </div>
              <div className="wf-approval-prompt">{gate.prompt}</div>
              <input
                className="wf-input"
                placeholder="Optional feedback for downstream agents..."
                value={feedback}
                onChange={(e) =>
                  setApprovalFeedback((prev) => ({
                    ...prev,
                    [gate.key]: e.target.value,
                  }))
                }
              />
              <div className="wf-approval-actions">
                <button
                  type="button"
                  className="wf-toolbar-btn run"
                  onClick={() =>
                    onSendApproval(runSnapshot.run_id, gate.signal, true, feedback)
                  }
                >
                  {approveLabel}
                </button>
                <button
                  type="button"
                  className="wf-toolbar-btn stop"
                  onClick={() =>
                    onSendApproval(runSnapshot.run_id, gate.signal, false, feedback)
                  }
                >
                  {rejectLabel}
                </button>
              </div>
            </div>
          );
        })}

      {/* ── Live Run Summary & Trace ── */}
      {runSnapshot ? (
        <>
          <div className="wf-metrics-row">
            <div className="wf-metric-box">
              <div className="wf-metric-label">Status</div>
              <div className="wf-metric-value" style={{ textTransform: 'capitalize' }}>
                {runSnapshot.status}
              </div>
            </div>
            <div className="wf-metric-box">
              <div className="wf-metric-label">Tokens</div>
              <div className="wf-metric-value">
                {totals.tokens > 0 ? totals.tokens.toLocaleString() : '—'}
              </div>
            </div>
            <div className="wf-metric-box">
              <div className="wf-metric-label">Duration</div>
              <div className="wf-metric-value">
                {totals.latencyMs > 0
                  ? `${(totals.latencyMs / 1000).toFixed(1)}s`
                  : '—'}
              </div>
            </div>
          </div>

          {runSnapshot.error && (
            <div className="wf-stream-item error">{runSnapshot.error}</div>
          )}

          {/* Step selector pills */}
          <div className="wf-field">
            <span className="wf-label">Step Trace</span>
            <div className="wf-trace-pills">
              {Object.entries(runSnapshot.nodes).map(([key, snap]) => (
                <button
                  key={key}
                  type="button"
                  className={`wf-trace-pill ${focusedNodeKey === key ? 'active' : ''}`}
                  onClick={() => onSelectNode(key)}
                >
                  {snap.status === 'running' && (
                    <LoaderIcon size={11} className="wf-spin" color="var(--warning)" aria-hidden="true" />
                  )}
                  {snap.status === 'succeeded' && (
                    <CheckCircleIcon size={11} color="var(--success)" aria-hidden="true" />
                  )}
                  {(snap.status === 'failed' || snap.status === 'needs_attention') && (
                    <XCircleIcon size={11} color="var(--danger)" aria-hidden="true" />
                  )}
                  {snap.status === 'waiting' && (
                    <PauseCircleIcon size={11} color="var(--warning)" aria-hidden="true" />
                  )}
                  <span>{stepLabels.get(key) ?? key}</span>
                </button>
              ))}
            </div>
          </div>

          {/* Focused Step Live Stream & Output */}
          {focusedNodeKey && focusedNode && (
            <div className="wf-subcard">
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                }}
              >
                <span className="wf-label">
                  {stepLabels.get(focusedNodeKey) ?? focusedNodeKey}
                </span>
                <span className="wf-badge">{focusedNode.status}</span>
              </div>

              {focusedNode.error && (
                <div className="wf-stream-item error">{focusedNode.error}</div>
              )}

              <FocusedNodeStream nodeKey={focusedNodeKey} isActive={isActive} />

              {focusedNode.output != null && (
                <div className="wf-field">
                  <span className="wf-label">Step Output</span>
                  <pre className="wf-output-pre">
                    {focusedOutputText}
                  </pre>
                </div>
              )}

              {focusedNode.metrics &&
                (focusedNode.metrics.latency_ms > 0 ||
                  focusedNode.metrics.token_input > 0 ||
                  focusedNode.metrics.model_used) && (
                  <div className="wf-help" style={{ fontFamily: 'var(--font-mono)' }}>
                    {[
                      focusedNode.metrics.model_used,
                      focusedNode.metrics.latency_ms
                        ? `${(focusedNode.metrics.latency_ms / 1000).toFixed(1)}s`
                        : '',
                      focusedNode.metrics.token_input || focusedNode.metrics.token_output
                        ? `in ${focusedNode.metrics.token_input} / out ${focusedNode.metrics.token_output} tok`
                        : '',
                    ]
                      .filter(Boolean)
                      .join(' · ')}
                  </div>
                )}
            </div>
          )}

          {/* Final Workflow Output */}
          {runSnapshot.status === 'succeeded' && finalOutputText && (
            <div className="wf-subcard">
              <span className="wf-label">Final Workflow Output</span>
              <pre className="wf-output-pre">{finalOutputText}</pre>
            </div>
          )}

          {/* Shared Session State Blackboard */}
          {Object.keys(runSnapshot.state ?? {}).length > 0 && (
            <details
              className="wf-details"
              onToggle={(e) => setStateOpen(e.currentTarget.open)}
            >
              <summary>
                Shared Session State ({Object.keys(runSnapshot.state).length} keys)
              </summary>
              {stateOpen && (
                <div className="wf-details-body">
                  <pre className="wf-output-pre">{serializedRunState}</pre>
                </div>
              )}
            </details>
          )}
        </>
      ) : (
        <div className="wf-help">
          Enter a test prompt above and press <strong>Run Test</strong> to watch each agent stream thoughts, tool calls, and shared state live on the canvas.
        </div>
      )}
    </div>
  );
});
