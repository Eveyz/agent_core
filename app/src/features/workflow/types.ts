// Unified ADK-style Workflow Studio types — mirror Rust WorkflowLibraryEntry,
// WorkflowDraftSpec, DraftStep, RunSnapshot, and live stream events.

export type DraftStepKind = 'agent' | 'router' | 'approval' | 'loop' | 'output';
export type TrustMode = 'inherit' | 'readonly' | 'trusted';
export type OnFailurePolicy = 'abort' | 'continue';
export type WorkflowLifecycle = 'transient' | 'draft' | 'published';

export type WorkflowLibraryScope =
  | { kind: 'session'; session_id: string }
  | { kind: 'project'; project_id: string; workspace: string }
  | { kind: 'user' };

export interface PublishedWorkflowReceipt {
  workflow_id: string;
  draft_id: string;
  draft_version: number;
  revision_id: string;
  revision_number: number;
  program_hash: string;
  published_at: string;
}

export interface InlineAgentBlueprint {
  name: string;
  description: string;
  system_prompt: string;
  model: string;
  skills: string[];
  tools: string[];
  permission_mode: string;
  max_iterations: number;
  max_context_tokens: number;
  icon: string;
  color: string;
}

export type AgentBinding =
  | { type: 'saved'; agent_id: string; revision_id?: string }
  | { type: 'inline'; blueprint: InlineAgentBlueprint };

export interface BranchGuard {
  router: string;
  branch: string;
}

export interface RetryPolicy {
  max_attempts: number;
  backoff_ms: number;
}

export interface RouterRule {
  field: string;
  op: '==' | '!=' | '>' | '>=' | '<' | '<=' | 'contains' | 'not_contains' | 'exists' | 'empty';
  value: string;
  targets: string[];
}

export interface RouterConfig {
  rules: RouterRule[];
  default: string[];
}

export type ValueExpr =
  | { source: 'literal'; value: unknown }
  | { source: 'run_input'; pointer?: string }
  | { source: 'node_output'; node: string; pointer?: string }
  | { source: 'state_key'; key: string; pointer?: string }
  | { source: 'template'; template: string }
  | { source: 'object'; fields: Record<string, ValueExpr> }
  | { source: 'array'; items: ValueExpr[] };

export interface DraftStep {
  key: string;
  label: string;
  kind: DraftStepKind;
  agent?: AgentBinding | null;
  instruction: string;
  output_key: string;
  model_override: string;
  max_iterations_override?: number | null;
  output_schema?: unknown | null;
  exclusive_workspace?: boolean | null;
  config: Record<string, unknown>;
  inputs: Record<string, ValueExpr>;
  after: string[];
  when?: BranchGuard | null;
  retry: RetryPolicy;
  timeout_ms?: number | null;
}

export interface WorkflowPolicy {
  max_concurrency: number;
  on_failure: OnFailurePolicy;
}

export interface WorkflowUiLayout {
  nodes?: Record<string, { x: number; y: number }>;
}

export interface WorkflowDraftSpec {
  name: string;
  description: string;
  input_schema: Record<string, unknown>;
  steps: DraftStep[];
  result: ValueExpr;
  policy: WorkflowPolicy;
  trust_mode: TrustMode;
  ui_layout: WorkflowUiLayout;
}

export interface WorkflowLibraryEntry {
  workflow_id: string;
  name: string;
  description: string;
  scope: WorkflowLibraryScope;
  lifecycle: WorkflowLifecycle;
  source_kind: 'runtime' | 'legacy';
  draft_id: string;
  draft_version: number;
  draft_status: string;
  program_hash: string;
  latest_revision?: PublishedWorkflowReceipt | null;
  updated_at: string;
  step_count?: number;
  workflow?: WorkflowDraftSpec | null;
  program?: {
    schema_version: number;
    nodes: Array<{ key: string; label?: string; after?: string[] }>;
    policy: WorkflowPolicy;
  } | null;
}

export interface WorkflowRuntimeRunSummary {
  run_id: string;
  status: string;
  trigger: string;
  created_at: string;
  updated_at: string;
  failed_nodes: string[];
}

export interface NodeMetrics {
  token_input: number;
  token_output: number;
  latency_ms: number;
  iterations: number;
  model_used: string;
}

export type NodeStatus =
  | 'pending'
  | 'scheduled'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'waiting'
  | 'needs_attention'
  | 'skipped';

export type RunStatus =
  | 'pending'
  | 'running'
  | 'waiting'
  | 'paused'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'needs_attention';

export interface NodeSnapshot {
  status: NodeStatus;
  attempt: number;
  output: unknown;
  artifacts: Array<{ id: string; media_type: string; sha256: string; path?: string }>;
  error: string;
  retryable: boolean;
  metrics: NodeMetrics;
  waiting_signal: string;
  waiting_prompt: string;
}

export interface RunSnapshot {
  run_id: string;
  request_id: string;
  status: RunStatus;
  last_sequence: number;
  nodes: Record<string, NodeSnapshot>;
  state: Record<string, unknown>;
  output: unknown;
  error: string;
}

export interface WorkflowEvent {
  run_id: string;
  sequence: number;
  created_at: string;
  kind: Record<string, unknown>;
}

export interface RunObservation {
  snapshot: RunSnapshot;
  events: WorkflowEvent[];
}

export interface WorkflowNodeStreamEvent {
  run_id: string;
  node_key: string;
  attempt: number;
  kind: 'turn_start' | 'thinking' | 'text' | 'tool_start' | 'tool_end' | 'approval_required';
  content: string;
  tool_name: string;
  tool_call_id: string;
  prompt_id: string;
  is_error: boolean;
  metadata: Record<string, unknown> | null;
}

export interface StreamLogItem {
  id: string;
  attempt?: number;
  kind: 'turn_start' | 'thinking' | 'text' | 'tool_start' | 'tool_end' | 'approval_required';
  content: string;
  tool_name?: string;
  tool_call_id?: string;
  is_error?: boolean;
  timestamp: number;
}

export interface PendingToolApproval {
  run_id: string;
  node_key: string;
  prompt_id: string;
  tool_name: string;
  tool_input: unknown;
  danger_level: string;
  explanation: string;
}

export interface ValidationIssue {
  severity: 'error' | 'warning';
  code: string;
  message: string;
  node_ids: string[];
}

export interface ValidationResult {
  valid: boolean;
  issues: ValidationIssue[];
}

export interface VariableChip {
  token: string;
  label: string;
  source: string;
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  tagline: string;
  pattern: 'sequential' | 'parallel' | 'loop' | 'hitl';
  draft: WorkflowDraftSpec;
}

export const TERMINAL_RUN_STATUSES = new Set<string>([
  'succeeded',
  'failed',
  'cancelled',
  'needs_attention',
]);

export const ROUTER_OPERATORS: Array<{ value: RouterRule['op']; label: string }> = [
  { value: '==', label: 'equals (==)' },
  { value: '!=', label: 'not equals (!=)' },
  { value: 'contains', label: 'contains' },
  { value: 'not_contains', label: 'not contains' },
  { value: '>', label: '>' },
  { value: '>=', label: '>=' },
  { value: '<', label: '<' },
  { value: '<=', label: '<=' },
  { value: 'exists', label: 'exists' },
  { value: 'empty', label: 'is empty' },
];
