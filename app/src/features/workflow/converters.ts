import type { Edge, Node } from '@xyflow/react';
import type { AgentDef } from '../agents/types';
import { computeAutoLayout } from './autoLayout';
import type {
  DraftStep,
  DraftStepKind,
  RouterConfig,
  VariableChip,
  WorkflowDraftSpec,
} from './types';

export interface StudioNodeData {
  step: DraftStep;
  [key: string]: unknown;
}

export function normalizeStep(raw: Partial<DraftStep>, index = 0): DraftStep {
  const key = raw.key && raw.key.trim() ? raw.key.trim() : `step_${index + 1}`;
  const kind: DraftStepKind = raw.kind ?? 'agent';
  return {
    key,
    label: raw.label && raw.label.trim() ? raw.label : key,
    kind,
    agent: raw.agent ?? null,
    instruction: raw.instruction ?? '',
    output_key: raw.output_key ?? '',
    model_override: raw.model_override ?? '',
    max_iterations_override: raw.max_iterations_override ?? null,
    output_schema: raw.output_schema ?? null,
    exclusive_workspace: raw.exclusive_workspace ?? (kind === 'agent' ? false : null),
    config: raw.config && typeof raw.config === 'object' ? { ...raw.config } : {},
    inputs: raw.inputs && typeof raw.inputs === 'object' ? { ...raw.inputs } : {},
    after: Array.isArray(raw.after) ? [...raw.after] : [],
    when: raw.when ?? null,
    retry: raw.retry ?? { max_attempts: 1, backoff_ms: 0 },
    timeout_ms: raw.timeout_ms ?? null,
  };
}

export function normalizeDraft(
  raw?: Partial<WorkflowDraftSpec> | null,
  fallbackName = 'Untitled Workflow',
  fallbackDescription = '',
): WorkflowDraftSpec {
  const steps = Array.isArray(raw?.steps)
    ? raw.steps.map((step, idx) => normalizeStep(step, idx))
    : [];
  return {
    name: raw?.name && raw.name.trim() ? raw.name : fallbackName,
    description: raw?.description ?? fallbackDescription,
    input_schema:
      raw?.input_schema && typeof raw.input_schema === 'object'
        ? raw.input_schema
        : {},
    steps,
    result: raw?.result ?? { source: 'literal', value: null },
    policy: {
      max_concurrency: raw?.policy?.max_concurrency || 4,
      on_failure: raw?.policy?.on_failure === 'continue' ? 'continue' : 'abort',
    },
    trust_mode:
      raw?.trust_mode === 'readonly' || raw?.trust_mode === 'trusted'
        ? raw.trust_mode
        : 'inherit',
    ui_layout:
      raw?.ui_layout && typeof raw.ui_layout === 'object'
        ? { nodes: { ...(raw.ui_layout.nodes ?? {}) } }
        : {},
  };
}

export function draftToReactFlow(
  draft: WorkflowDraftSpec,
): { nodes: Node[]; edges: Edge[] } {
  const normalized = normalizeDraft(draft);
  const autoPositions = computeAutoLayout(normalized.steps);
  const savedLayout = normalized.ui_layout.nodes ?? {};

  const nodes: Node[] = normalized.steps.map((step) => {
    const saved = savedLayout[step.key];
    const position =
      saved && Number.isFinite(saved.x) && Number.isFinite(saved.y)
        ? { x: saved.x, y: saved.y }
        : autoPositions[step.key] ?? { x: 0, y: 0 };

    return {
      id: step.key,
      type: step.kind,
      position,
      data: { step } as StudioNodeData,
    };
  });

  const stepByKey = new Map(normalized.steps.map((s) => [s.key, s]));
  const edges: Edge[] = [];
  for (const step of normalized.steps) {
    for (const dep of step.after) {
      if (!stepByKey.has(dep)) continue;
      const isConditional = step.when?.router === dep;
      const branchLabel = isConditional ? step.when?.branch ?? '' : '';
      edges.push({
        id: `${dep}->${step.key}`,
        source: dep,
        target: step.key,
        label: branchLabel || undefined,
        animated: false,
        data: isConditional
          ? { conditional: true, router: dep, branch: branchLabel }
          : undefined,
      });
    }
  }

  return { nodes, edges };
}

export function reactFlowToDraft(
  baseDraft: WorkflowDraftSpec,
  nodes: Node[],
  edges: Edge[],
): WorkflowDraftSpec {
  const incomingByTarget = new Map<string, string[]>();
  for (const edge of edges) {
    const list = incomingByTarget.get(edge.target) ?? [];
    if (!list.includes(edge.source)) {
      list.push(edge.source);
    }
    incomingByTarget.set(edge.target, list);
  }

  const nodeMap = new Map(nodes.map((n) => [n.id, n]));
  const layoutNodes: Record<string, { x: number; y: number }> = {};

  const steps: DraftStep[] = nodes.map((node, idx) => {
    const rawStep = (node.data as StudioNodeData | undefined)?.step;
    const step = normalizeStep(
      {
        ...rawStep,
        key: node.id,
        kind: (rawStep?.kind ?? (node.type as DraftStepKind) ?? 'agent') as DraftStepKind,
      },
      idx,
    );

    const after = (incomingByTarget.get(node.id) ?? []).filter((src) =>
      nodeMap.has(src),
    );
    step.after = after;

    // Auto-wire BranchGuard if an upstream Router explicitly targets this step
    // (or keep an existing valid guard when router is still in `after`).
    let resolvedWhen = step.when && after.includes(step.when.router) ? step.when : null;
    for (const depKey of after) {
      const parentNode = nodeMap.get(depKey);
      const parentStep = (parentNode?.data as StudioNodeData | undefined)?.step;
      if (parentStep?.kind === 'router') {
        const routerCfg = (parentStep.config?.router ?? parentStep.config) as
          | Partial<RouterConfig>
          | undefined;
        const rules = Array.isArray(routerCfg?.rules) ? routerCfg.rules : [];
        const defaults = Array.isArray(routerCfg?.default) ? routerCfg.default : [];
        const referenced =
          rules.some((r) => Array.isArray(r.targets) && r.targets.includes(node.id)) ||
          defaults.includes(node.id);
        if (referenced || rules.length > 0 || defaults.length > 0) {
          resolvedWhen = { router: depKey, branch: node.id };
          break;
        }
      }
    }
    step.when = resolvedWhen;

    layoutNodes[node.id] = {
      x: Math.round(node.position.x),
      y: Math.round(node.position.y),
    };

    return step;
  });

  return {
    ...baseDraft,
    steps,
    // Backend automatically resolves null literal result to the terminal node.
    result: { source: 'literal', value: null },
    ui_layout: { nodes: layoutNodes },
  };
}

/**
 * Compute all upstream template variables reachable by `currentStepKey`,
 * so the Prompt Editor can offer one-click `{{var}}` chips.
 */
export function extractAvailableVariables(
  steps: DraftStep[],
  currentStepKey: string,
  insideLoop = false,
): VariableChip[] {
  const chips: VariableChip[] = [
    { token: '{{input}}', label: 'input', source: 'Workflow Input' },
  ];

  if (insideLoop) {
    chips.push(
      { token: '{{iteration}}', label: 'iteration', source: 'Loop' },
      { token: '{{max_iterations}}', label: 'max_iterations', source: 'Loop' },
      { token: '{{previous_output}}', label: 'previous_output', source: 'Loop' },
    );
  }

  // BFS ancestors from currentStepKey
  const byKey = new Map(steps.map((s) => [s.key, s]));
  const ancestors = new Set<string>();
  const queue = [...(byKey.get(currentStepKey)?.after ?? [])];
  while (queue.length > 0) {
    const key = queue.shift()!;
    if (ancestors.has(key)) continue;
    ancestors.add(key);
    const parent = byKey.get(key);
    if (parent) {
      for (const dep of parent.after) {
        if (!ancestors.has(dep)) queue.push(dep);
      }
    }
  }

  const seenTokens = new Set(chips.map((c) => c.token));
  for (const step of steps) {
    if (!ancestors.has(step.key)) continue;
    if (step.output_key.trim()) {
      const token = `{{${step.output_key.trim()}}}`;
      if (!seenTokens.has(token)) {
        seenTokens.add(token);
        chips.push({
          token,
          label: step.output_key.trim(),
          source: step.label || step.key,
        });
      }
    } else {
      const token = `{{steps.${step.key}.output}}`;
      if (!seenTokens.has(token)) {
        seenTokens.add(token);
        chips.push({
          token,
          label: `${step.key}.output`,
          source: step.label || step.key,
        });
      }
    }
  }

  return chips;
}

export function resolveAgentDisplay(
  step: DraftStep,
  agents: AgentDef[],
): { name: string; model: string; toolsCount: number; color?: string; isInline: boolean } {
  if (!step.agent) {
    return { name: 'Unassigned', model: '', toolsCount: 0, isInline: false };
  }
  if (step.agent.type === 'inline') {
    const bp = step.agent.blueprint;
    return {
      name: bp.name || step.label,
      model: step.model_override || bp.model || 'Default model',
      toolsCount: bp.tools?.length ?? 0,
      color: bp.color || undefined,
      isInline: true,
    };
  }
  const agentId = step.agent.agent_id;
  const saved = agents.find((a) => a.id === agentId);
  return {
    name: saved?.name ?? 'Missing Agent',
    model: step.model_override || saved?.model || 'Default model',
    toolsCount: saved?.tools?.length ?? 0,
    color: saved?.color || undefined,
    isInline: false,
  };
}
