import { createContext, memo, useContext, useMemo } from 'react';
import { Handle, Position, type NodeProps } from '@xyflow/react';
import BotIcon from 'lucide-react/dist/esm/icons/bot.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import RepeatIcon from 'lucide-react/dist/esm/icons/repeat.mjs';
import FlagIcon from 'lucide-react/dist/esm/icons/flag.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle.mjs';
import XCircleIcon from 'lucide-react/dist/esm/icons/x-circle.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader-2.mjs';
import PauseCircleIcon from 'lucide-react/dist/esm/icons/pause-circle.mjs';
import AlertTriangleIcon from 'lucide-react/dist/esm/icons/alert-triangle.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import LayersIcon from 'lucide-react/dist/esm/icons/layers.mjs';
import { useAppSelector } from '../../hooks/useAppDispatch';
import { resolveAgentDisplay } from '../../features/workflow/converters';
import type {
  DraftStep,
  DraftStepKind,
  NodeSnapshot,
  ValidationIssue,
} from '../../features/workflow/types';

export interface StudioCanvasActions {
  onQuickAddNext?: (sourceKey: string) => void;
  onQuickAddParallel?: (sourceKey: string) => void;
}

export const StudioCanvasActionsContext = createContext<StudioCanvasActions>({});

export interface StudioCanvasNodeData {
  step: DraftStep;
  agentDisplay?: {
    name: string;
    model: string;
    toolsCount: number;
    color?: string;
    isInline: boolean;
  };
  snapshot?: NodeSnapshot;
  liveActivity?: string;
  issues?: ValidationIssue[];
  onQuickAddNext?: (sourceKey: string) => void;
  onQuickAddParallel?: (sourceKey: string) => void;
  [key: string]: unknown;
}

const KIND_META: Record<
  DraftStepKind,
  { label: string; color: string; Icon: typeof BotIcon }
> = {
  agent: { label: 'LLM Agent', color: 'var(--accent)', Icon: BotIcon },
  router: { label: 'Router', color: 'var(--warning)', Icon: GitBranchIcon },
  approval: { label: 'Human Approval', color: '#ec4899', Icon: ShieldCheckIcon },
  loop: { label: 'Loop Agent', color: '#8b5cf6', Icon: RepeatIcon },
  output: { label: 'Final Output', color: 'var(--success)', Icon: FlagIcon },
};

function formatDuration(ms: number): string {
  if (!ms) return '';
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function formatTokens(inTok: number, outTok: number): string {
  const total = inTok + outTok;
  if (!total) return '';
  if (total >= 1000) return `${(total / 1000).toFixed(1)}k tok`;
  return `${total} tok`;
}

export function StudioNodeCard({ id, data, selected }: NodeProps) {
  const d = data as StudioCanvasNodeData;
  const step = d.step;
  const kind: DraftStepKind = step?.kind ?? 'agent';
  const meta = KIND_META[kind] ?? KIND_META.agent;
  const Icon = meta.Icon;

  // Narrow per-node Redux subscriptions: returns primitives or stable refs so
  // high-frequency token streaming and unrelated node transitions cause ZERO re-renders!
  const storeStatus = useAppSelector((s) => s.workflow.nodeStatusById[id]);
  const latencyMs = useAppSelector(
    (s) => s.workflow.runSnapshot?.nodes[id]?.metrics?.latency_ms ?? 0,
  );
  const tokenInput = useAppSelector(
    (s) => s.workflow.runSnapshot?.nodes[id]?.metrics?.token_input ?? 0,
  );
  const tokenOutput = useAppSelector(
    (s) => s.workflow.runSnapshot?.nodes[id]?.metrics?.token_output ?? 0,
  );
  const storeLiveActivity = useAppSelector((s) => s.workflow.nodeLiveActivity[id]);
  const storeIssues = useAppSelector((s) => s.workflow.issuesByNode[id]);
  const isExecuting = useAppSelector((s) => s.workflow.isExecuting);

  const savedAgentId =
    kind === 'agent' && step?.agent?.type === 'saved' ? step.agent.agent_id : null;
  const savedAgent = useAppSelector((s) =>
    savedAgentId ? s.agents.agents.find((a) => a.id === savedAgentId) : undefined,
  );
  const canvasActions = useContext(StudioCanvasActionsContext);

  const agentDisplay = useMemo(() => {
    if (d.agentDisplay) return d.agentDisplay;
    if (kind !== 'agent' || !step) return undefined;
    return resolveAgentDisplay(step, savedAgent ? [savedAgent] : []);
  }, [d.agentDisplay, kind, savedAgent, step]);

  const status = storeStatus ?? d.snapshot?.status;
  const liveActivity = status === 'running' ? storeLiveActivity ?? d.liveActivity : undefined;
  const issues = storeIssues ?? d.issues;
  const onQuickAddNext = isExecuting
    ? undefined
    : d.onQuickAddNext ?? canvasActions.onQuickAddNext;
  const onQuickAddParallel = isExecuting
    ? undefined
    : d.onQuickAddParallel ?? canvasActions.onQuickAddParallel;

  const color =
    kind === 'agent' && agentDisplay?.color ? agentDisplay.color : meta.color;

  const statusClass = status ? `status-${status}` : '';
  const hasErrorIssue = issues?.some((i) => i.severity === 'error');
  const hasWarnIssue = !hasErrorIssue && issues && issues.length > 0;

  const loopSteps =
    kind === 'loop' && Array.isArray(step.config?.body_steps)
      ? (step.config.body_steps as DraftStep[])
      : [];
  const routerRulesCount =
    kind === 'router' && Array.isArray(step.config?.rules)
      ? step.config.rules.length
      : 0;

  const durationText = formatDuration(latencyMs || d.snapshot?.metrics?.latency_ms || 0);
  const tokenText = formatTokens(
    tokenInput || d.snapshot?.metrics?.token_input || 0,
    tokenOutput || d.snapshot?.metrics?.token_output || 0,
  );

  return (
    <div
      className={`wf-node ${selected ? 'selected' : ''} ${statusClass}`}
      style={{ '--node-color': color } as React.CSSProperties}
    >
      <Handle type="target" position={Position.Top} className="wf-node-handle" />
      <div className="wf-node-accent-bar" />

      <div className="wf-node-body">
        <div className="wf-node-header">
          <span className="wf-node-icon">
            <Icon size={14} aria-hidden="true" />
          </span>
          <div className="wf-node-title-wrap">
            <div className="wf-node-kind">{meta.label}</div>
            <div className="wf-node-label" title={step?.label || id}>
              {step?.label || id}
            </div>
          </div>

          {status === 'running' && (
            <LoaderIcon size={15} className="wf-spin" color="var(--warning)" aria-label="Running" />
          )}
          {status === 'succeeded' && (
            <CheckCircleIcon size={15} color="var(--success)" aria-label="Succeeded" />
          )}
          {(status === 'failed' || status === 'needs_attention') && (
            <XCircleIcon size={15} color="var(--danger)" aria-label="Failed" />
          )}
          {status === 'waiting' && (
            <PauseCircleIcon size={15} color="var(--warning)" aria-label="Waiting for approval" />
          )}
          {!status && (hasErrorIssue || hasWarnIssue) && (
            <span title={issues?.map((i) => i.message).join('; ')}>
              <AlertTriangleIcon
                size={14}
                color={hasErrorIssue ? 'var(--danger)' : 'var(--warning)'}
                aria-label="Validation issue"
              />
            </span>
          )}
        </div>

        <div className="wf-node-meta">
          {kind === 'agent' && agentDisplay && (
            <>
              <span className="wf-node-chip">
                {agentDisplay.isInline ? 'Inline' : 'Saved'} · {agentDisplay.model}
              </span>
              {agentDisplay.toolsCount > 0 && (
                <span className="wf-node-chip">
                  {agentDisplay.toolsCount} tool{agentDisplay.toolsCount > 1 ? 's' : ''}
                </span>
              )}
            </>
          )}
          {kind === 'router' && (
            <span className="wf-node-chip">
              {routerRulesCount} rule{routerRulesCount === 1 ? '' : 's'}
            </span>
          )}
          {kind === 'loop' && (
            <>
              <span className="wf-node-chip">
                max {Number(step.config?.max_iterations ?? 3)}x
              </span>
              {loopSteps.length > 0 && (
                <span className="wf-node-chip">
                  {loopSteps.map((s) => s.label || s.key).join(' → ')}
                </span>
              )}
            </>
          )}
          {kind === 'approval' && (
            <span className="wf-node-chip">HITL Pause Gate</span>
          )}
          {step?.output_key && (
            <span className="wf-node-chip state-key" title={`Writes to shared state: {{${step.output_key}}}`}>
              → {`{{${step.output_key}}}`}
            </span>
          )}
        </div>

        {(liveActivity || durationText || tokenText || status === 'waiting' || status === 'skipped') && (
          <div className="wf-node-runtime-strip">
            <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {status === 'running'
                ? liveActivity || 'Running…'
                : status === 'waiting'
                  ? 'Awaiting approval…'
                  : status === 'skipped'
                    ? 'Skipped (branch)'
                    : status === 'failed'
                      ? 'Failed'
                      : durationText || 'Done'}
            </span>
            {(durationText || tokenText) && status !== 'running' && (
              <span>{[durationText, tokenText].filter(Boolean).join(' · ')}</span>
            )}
          </div>
        )}
      </div>

      {kind !== 'output' && (
        <Handle type="source" position={Position.Bottom} className="wf-node-handle" />
      )}

      {kind !== 'output' && onQuickAddNext && (
        <div className="wf-node-quick-add nodrag nopan">
          <button
            type="button"
            className="wf-quick-add-btn"
            title="Append next step below"
            onClick={(e) => {
              e.stopPropagation();
              onQuickAddNext(id);
            }}
          >
            <PlusIcon size={10} aria-hidden="true" />
            Next
          </button>
          {onQuickAddParallel && (
            <button
              type="button"
              className="wf-quick-add-btn"
              title="Add parallel sibling branch"
              onClick={(e) => {
                e.stopPropagation();
                onQuickAddParallel(id);
              }}
            >
              <LayersIcon size={10} aria-hidden="true" />
              Parallel
            </button>
          )}
        </div>
      )}
    </div>
  );
}

const MemoNode = memo(StudioNodeCard);

export const studioNodeTypes = {
  agent: MemoNode,
  router: MemoNode,
  approval: MemoNode,
  loop: MemoNode,
  output: MemoNode,
};
