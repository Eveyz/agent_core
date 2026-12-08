import type { AgentDef } from '../agents/types';
import { computeAutoLayout, slugifyStepKey } from './autoLayout';
import type {
  DraftStep,
  DraftStepKind,
  InlineAgentBlueprint,
  WorkflowDraftSpec,
  WorkflowTemplate,
} from './types';

export function makeInlineBlueprint(
  partial: Partial<InlineAgentBlueprint> & { name: string },
): InlineAgentBlueprint {
  return {
    description: '',
    system_prompt: `You are ${partial.name}, a specialist AI agent working as part of a multi-agent workflow.`,
    model: '',
    skills: [],
    tools: [],
    permission_mode: 'standard',
    max_iterations: 15,
    max_context_tokens: 32000,
    icon: '',
    color: '',
    ...partial,
  };
}

export function createDefaultStep(
  kind: DraftStepKind,
  existingKeys: Set<string>,
  options?: {
    label?: string;
    after?: string[];
    savedAgent?: AgentDef;
  },
): DraftStep {
  const defaultLabel =
    options?.label ??
    options?.savedAgent?.name ??
    (kind === 'agent'
      ? 'LLM Agent'
      : kind === 'router'
        ? 'Condition Router'
        : kind === 'approval'
          ? 'Human Approval'
          : kind === 'loop'
            ? 'Refinement Loop'
            : 'Final Output');

  const key = slugifyStepKey(defaultLabel, existingKeys);
  const after = options?.after ?? [];

  if (kind === 'agent') {
    const binding = options?.savedAgent
      ? { type: 'saved' as const, agent_id: options.savedAgent.id, revision_id: '' }
      : {
          type: 'inline' as const,
          blueprint: makeInlineBlueprint({ name: defaultLabel }),
        };
    return {
      key,
      label: defaultLabel,
      kind: 'agent',
      agent: binding,
      instruction:
        after.length === 0
          ? 'Complete the following task:\n\n{{input}}'
          : 'Continue the workflow using the upstream results and original request:\n\n{{input}}',
      output_key: `${key}_output`,
      model_override: '',
      max_iterations_override: null,
      output_schema: null,
      exclusive_workspace: false,
      config: {},
      inputs: {},
      after,
      when: null,
      retry: { max_attempts: 1, backoff_ms: 0 },
      timeout_ms: null,
    };
  }

  if (kind === 'router') {
    return {
      key,
      label: defaultLabel,
      kind: 'router',
      agent: null,
      instruction: '',
      output_key: '',
      model_override: '',
      max_iterations_override: null,
      output_schema: null,
      exclusive_workspace: null,
      config: {
        rules: [],
        default: [],
      },
      inputs: {},
      after,
      when: null,
      retry: { max_attempts: 1, backoff_ms: 0 },
      timeout_ms: null,
    };
  }

  if (kind === 'approval') {
    return {
      key,
      label: defaultLabel,
      kind: 'approval',
      agent: null,
      instruction:
        'Please review the progress so far and decide whether to continue:\n\n{{input}}',
      output_key: `${key}_decision`,
      model_override: '',
      max_iterations_override: null,
      output_schema: null,
      exclusive_workspace: null,
      config: {
        approve_label: 'Approve & Continue',
        reject_label: 'Reject',
      },
      inputs: {},
      after,
      when: null,
      retry: { max_attempts: 1, backoff_ms: 0 },
      timeout_ms: null,
    };
  }

  if (kind === 'loop') {
    const bodySteps: DraftStep[] = [
      {
        key: 'drafter',
        label: 'Drafter',
        kind: 'agent',
        agent: {
          type: 'inline',
          blueprint: makeInlineBlueprint({
            name: 'Drafter',
            system_prompt:
              'You draft and iteratively improve content based on feedback. Be thorough and concise.',
          }),
        },
        instruction:
          'Iteration {{iteration}} of {{max_iterations}}.\nTask: {{input}}\nPrevious feedback/draft: {{previous_output}}\n\nProduce an improved draft.',
        output_key: 'current_draft',
        model_override: '',
        max_iterations_override: null,
        output_schema: null,
        exclusive_workspace: false,
        config: {},
        inputs: {},
        after: [],
        when: null,
        retry: { max_attempts: 1, backoff_ms: 0 },
        timeout_ms: null,
      },
      {
        key: 'critic',
        label: 'Critic',
        kind: 'agent',
        agent: {
          type: 'inline',
          blueprint: makeInlineBlueprint({
            name: 'Critic',
            system_prompt:
              'You review drafts rigorously. If the draft meets a high standard, include EXIT_LOOP at the end along with the polished version; otherwise list specific concrete improvements.',
          }),
        },
        instruction:
          'Review this draft against the original request ({{input}}):\n\n{{current_draft}}\n\nIf ready, output the final version and include EXIT_LOOP. Otherwise provide actionable critique.',
        output_key: 'critique',
        model_override: '',
        max_iterations_override: null,
        output_schema: null,
        exclusive_workspace: false,
        config: {},
        inputs: {},
        after: ['drafter'],
        when: null,
        retry: { max_attempts: 1, backoff_ms: 0 },
        timeout_ms: null,
      },
    ];
    return {
      key,
      label: defaultLabel,
      kind: 'loop',
      agent: null,
      instruction: '',
      output_key: `${key}_result`,
      model_override: '',
      max_iterations_override: null,
      output_schema: null,
      exclusive_workspace: null,
      config: {
        max_iterations: 3,
        exit_field: '',
        exit_value: '',
        body_steps: bodySteps,
      },
      inputs: {},
      after,
      when: null,
      retry: { max_attempts: 1, backoff_ms: 0 },
      timeout_ms: null,
    };
  }

  return {
    key,
    label: defaultLabel,
    kind: 'output',
    agent: null,
    instruction: '',
    output_key: '',
    model_override: '',
    max_iterations_override: null,
    output_schema: null,
    exclusive_workspace: null,
    config: {},
    inputs: {},
    after,
    when: null,
    retry: { max_attempts: 1, backoff_ms: 0 },
    timeout_ms: null,
  };
}

export function createBlankDraft(name = 'New Agent Workflow'): WorkflowDraftSpec {
  const firstStep = createDefaultStep('agent', new Set(), { label: 'Lead Agent' });
  const steps = [firstStep];
  return {
    name,
    description: '',
    input_schema: {},
    steps,
    result: { source: 'literal', value: null },
    policy: { max_concurrency: 4, on_failure: 'abort' },
    trust_mode: 'inherit',
    ui_layout: { nodes: computeAutoLayout(steps) },
  };
}

function buildTemplateDraft(
  name: string,
  description: string,
  steps: DraftStep[],
): WorkflowDraftSpec {
  return {
    name,
    description,
    input_schema: {},
    steps,
    result: { source: 'literal', value: null },
    policy: { max_concurrency: 4, on_failure: 'abort' },
    trust_mode: 'inherit',
    ui_layout: { nodes: computeAutoLayout(steps) },
  };
}

export function getAdkTemplates(): WorkflowTemplate[] {
  const seqSteps: DraftStep[] = [
    {
      ...createDefaultStep('agent', new Set(), { label: 'Researcher' }),
      key: 'researcher',
      label: 'Researcher',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Researcher',
          system_prompt:
            'You gather structured facts, key context, and evidence on the requested topic.',
          tools: ['read_file', 'grep', 'glob', 'list_directory', 'web_search', 'web_fetch'],
        }),
      },
      instruction: 'Research the following topic and collect concrete findings:\n\n{{input}}',
      output_key: 'research_notes',
    },
    {
      ...createDefaultStep('agent', new Set(['researcher']), {
        label: 'Writer',
        after: ['researcher'],
      }),
      key: 'writer',
      label: 'Writer',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Writer',
          system_prompt:
            'You synthesize research notes into a clear, well-structured deliverable.',
        }),
      },
      instruction:
        'Using the research notes below, write a concise and actionable response for: {{input}}\n\nResearch Notes:\n{{research_notes}}',
      output_key: 'draft_doc',
      after: ['researcher'],
    },
    {
      ...createDefaultStep('agent', new Set(['researcher', 'writer']), {
        label: 'Reviewer',
        after: ['writer'],
      }),
      key: 'reviewer',
      label: 'Reviewer',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Reviewer',
          system_prompt:
            'You fact-check, tighten prose, fix gaps, and output the polished final response.',
        }),
      },
      instruction:
        'Review and polish the draft below so it directly answers "{{input}}":\n\n{{draft_doc}}',
      output_key: 'final_answer',
      after: ['writer'],
    },
  ];

  const parallelSteps: DraftStep[] = [
    {
      ...createDefaultStep('agent', new Set(), { label: 'Technical Analyst' }),
      key: 'tech_analyst',
      label: 'Technical Analyst',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Technical Analyst',
          system_prompt:
            'You analyze technical feasibility, architecture tradeoffs, and implementation risks.',
          tools: ['read_file', 'grep', 'glob', 'list_directory'],
        }),
      },
      instruction: 'Analyze the technical aspects and risks of:\n\n{{input}}',
      output_key: 'technical_view',
    },
    {
      ...createDefaultStep('agent', new Set(['tech_analyst']), {
        label: 'Product Analyst',
      }),
      key: 'product_analyst',
      label: 'Product Analyst',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Product Analyst',
          system_prompt:
            'You evaluate user value, UX simplicity, adoption friction, and priority.',
        }),
      },
      instruction: 'Analyze the user impact and product tradeoffs of:\n\n{{input}}',
      output_key: 'product_view',
    },
    {
      ...createDefaultStep('agent', new Set(['tech_analyst', 'product_analyst']), {
        label: 'Synthesizer',
        after: ['tech_analyst', 'product_analyst'],
      }),
      key: 'synthesizer',
      label: 'Synthesizer',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Synthesizer',
          system_prompt:
            'You combine multiple independent perspectives into one crisp executive recommendation.',
        }),
      },
      instruction:
        'Synthesize both analyses into a final recommendation for "{{input}}".\n\nTechnical View:\n{{technical_view}}\n\nProduct View:\n{{product_view}}',
      output_key: 'synthesis',
      after: ['tech_analyst', 'product_analyst'],
    },
  ];

  const loopBase = createDefaultStep('loop', new Set(['planner']), {
    label: 'Draft & Critique Loop',
    after: ['planner'],
  });
  const loopSteps: DraftStep[] = [
    {
      ...createDefaultStep('agent', new Set(), { label: 'Planner' }),
      key: 'planner',
      label: 'Planner',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Planner',
          system_prompt: 'Create a clear outline and evaluation rubric for the user request.',
        }),
      },
      instruction: 'Create a structured plan and success criteria for:\n\n{{input}}',
      output_key: 'plan',
    },
    {
      ...loopBase,
      key: 'refine_loop',
      label: 'Draft & Critique Loop',
      output_key: 'refined_result',
      after: ['planner'],
    },
  ];

  const hitlSteps: DraftStep[] = [
    {
      ...createDefaultStep('agent', new Set(), { label: 'Proposal Agent' }),
      key: 'proposer',
      label: 'Proposal Agent',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Proposal Agent',
          system_prompt: 'Analyze the request and propose a concrete action plan for human review.',
        }),
      },
      instruction: 'Prepare an action proposal for:\n\n{{input}}',
      output_key: 'proposal',
    },
    {
      ...createDefaultStep('approval', new Set(['proposer']), {
        label: 'Human Approval',
        after: ['proposer'],
      }),
      key: 'approval_gate',
      label: 'Human Approval',
      instruction: 'Review the proposal before execution:\n\n{{proposal}}',
      output_key: 'approval',
      after: ['proposer'],
    },
    {
      ...createDefaultStep('router', new Set(['proposer', 'approval_gate']), {
        label: 'Decision Router',
        after: ['approval_gate'],
      }),
      key: 'decision_router',
      label: 'Decision Router',
      config: {
        rules: [
          {
            field: 'approved',
            op: '==',
            value: 'true',
            targets: ['executor'],
          },
        ],
        default: ['reviser'],
      },
      after: ['approval_gate'],
    },
    {
      ...createDefaultStep('agent', new Set(['proposer', 'approval_gate', 'decision_router']), {
        label: 'Executor',
        after: ['decision_router'],
      }),
      key: 'executor',
      label: 'Executor',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Executor',
          system_prompt: 'Execute the approved plan cleanly and report results.',
        }),
      },
      instruction:
        'The proposal was approved (feedback: {{approval.feedback}}). Execute and summarize:\n\n{{proposal}}',
      output_key: 'execution_result',
      after: ['decision_router'],
      when: { router: 'decision_router', branch: 'executor' },
    },
    {
      ...createDefaultStep(
        'agent',
        new Set(['proposer', 'approval_gate', 'decision_router', 'executor']),
        {
          label: 'Reviser',
          after: ['decision_router'],
        },
      ),
      key: 'reviser',
      label: 'Reviser',
      agent: {
        type: 'inline',
        blueprint: makeInlineBlueprint({
          name: 'Reviser',
          system_prompt: 'Revise the proposal based on human rejection feedback.',
        }),
      },
      instruction:
        'The proposal was rejected with feedback: {{approval.feedback}}.\nRevise the proposal:\n\n{{proposal}}',
      output_key: 'revised_proposal',
      after: ['decision_router'],
      when: { router: 'decision_router', branch: 'reviser' },
    },
  ];

  return [
    {
      id: 'sequential',
      name: 'Sequential Pipeline',
      tagline: 'Researcher → Writer → Reviewer sharing state via output_key',
      pattern: 'sequential',
      draft: buildTemplateDraft(
        'Sequential Research Pipeline',
        'ADK Sequential pattern: chained specialists sharing outputs via state keys.',
        seqSteps,
      ),
    },
    {
      id: 'parallel',
      name: 'Parallel Multi-Angle Analysis',
      tagline: 'Run independent analysts concurrently, then synthesize',
      pattern: 'parallel',
      draft: buildTemplateDraft(
        'Parallel Analysis & Synthesis',
        'ADK Parallel fan-out + join: concurrent specialist passes merged by a Synthesizer.',
        parallelSteps,
      ),
    },
    {
      id: 'loop',
      name: 'Iterative Loop (Draft ↔ Critic)',
      tagline: 'ADK LoopAgent pattern: refine up to N rounds with EXIT_LOOP',
      pattern: 'loop',
      draft: buildTemplateDraft(
        'Iterative Draft & Critique',
        'ADK Loop pattern: Planner followed by an iterative Drafter ↔ Critic refinement loop.',
        loopSteps,
      ),
    },
    {
      id: 'hitl',
      name: 'Human-in-the-Loop Approval',
      tagline: 'Pause for approval, then route to Executor or Reviser',
      pattern: 'hitl',
      draft: buildTemplateDraft(
        'Approval-Gated Workflow',
        'Pause for human confirmation with feedback, then branch via conditional Router.',
        hitlSteps,
      ),
    },
  ];
}
