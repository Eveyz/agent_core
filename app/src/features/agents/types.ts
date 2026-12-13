// Agent feature types — mirror the Rust AgentDef / AgentHistoryEntry structs.

export interface AgentDef {
  id: string;
  name: string;
  description: string;
  system_prompt: string;
  /** "provider/model" or "" for the global default model. */
  model: string;
  skills: string[];
  /** Tool names; empty = inherit all available tools. */
  tools: string[];
  permission_mode: string;
  permission_rules: unknown;
  max_iterations: number;
  max_context_tokens: number;
  /** 0 = stateless, 1 = standard, 2 = deep. */
  memory_enabled: number;
  /** Empty = per-agent isolated memory; non-empty = shared group. */
  memory_group: string;
  icon: string;
  color: string;
  created_at: string;
  updated_at: string;
}

export interface AgentHistoryEntry {
  id: string;
  agent_id: string;
  session_id: string;
  workflow_run_id: string;
  trigger: string;
  input: string;
  output: string;
  iterations_used: number;
  success: boolean;
  model_used: string;
  token_input: number;
  token_output: number;
  process_time_ms: number;
  created_at: string;
}

export interface AgentMemoryRecord {
  id: string;
  role: string;
  content: string;
  importance: number;
  category: string;
  created_at: string;
}

export interface ChannelMembership {
  channel_id: string;
  agent_id: string;
  role: 'lead' | 'member';
  joined_at: string;
}

export interface Channel {
  id: string;
  title: string;
  project_id: string;
  lead_agent_id: string;
  session_id: string;
  instructions: string;
  collaboration_mode?: 'lead' | 'roundtable' | string;
  unread_count: number;
  created_at: string;
  updated_at: string;
  members: ChannelMembership[];
}

export type ChannelEntryType =
  | 'user_post'
  | 'agent_post'
  | 'delegation_card'
  | 'approval_request'
  | 'input_request'
  | 'run_status'
  | 'membership_event';

export interface ChannelEntry {
  id: string;
  channel_id: string;
  run_id?: string | null;
  entry_type: ChannelEntryType;
  author: string;
  payload: Record<string, unknown>;
  sequence: number;
  created_at: string;
  updated_at: string;
}

export interface ChannelListItem {
  channel_id: string;
  title: string;
  is_direct: boolean;
  lead_agent_id: string;
  member_previews: string[];
  last_entry_preview: string;
  last_author: string;
  last_activity_at: string;
  unread_count: number;
  run_state: string;
  queue_depth: number;
  needs_user_action: boolean;
}

export interface ChannelListPage {
  items: ChannelListItem[];
}

export interface QueuedRunView {
  run_id: string;
  request_entry_id: string;
  queue_position: number;
  enqueued_at: string;
  speaker_plan_snapshot?: { agent_ids?: string[]; optional_reply?: boolean };
}

export interface AgentTurnLedger {
  id: string;
  run_id: string;
  agent_id: string;
  ordinal: number;
  kind?: string;
  status: string;
  started_at?: string | null;
  completed_at?: string | null;
  agent_post_id?: string | null;
  error?: string;
  objective?: string;
}

export interface RoomBoard {
  goal: string;
  status: string;
  decisions: string[];
  open_questions: string[];
  notes: string[];
  artifacts: string[];
  updated_by: string;
  updated_at: string;
}

export interface RunOutcome {
  successful_post_ids: string[];
  failed_agents: string[];
  passed_agents: string[];
  cancelled_agents: string[];
  final_post_id?: string | null;
}

export interface ChannelRunView {
  run: {
    id: string;
    channel_id: string;
    status: string;
    current_speaker?: string;
    request_entry_id?: string;
    summary?: string;
    error?: string;
  };
  turns: AgentTurnLedger[];
  outcome?: RunOutcome | null;
}

export interface ChannelLiveTurn {
  turn_id: string;
  agent_id: string;
  overlay_revision: number;
  blocks: unknown[];
}

export interface PendingAction {
  kind: string;
  run_id: string;
  turn_id?: string | null;
  prompt: string;
}

export interface ChannelArtifact {
  relative_path: string;
  size: number;
  is_dir: boolean;
}

export interface AgentConversation {
  id: string;
  agent_id: string;
  project_id: string;
  session_id: string;
  unread_count: number;
  created_at: string;
  updated_at: string;
}

export interface AgentConversationToolCall {
  id: string;
  function: { name: string; arguments: string };
}

export interface AgentConversationMessage {
  role: string;
  content: string;
  model?: string;
  tool_calls?: AgentConversationToolCall[];
  tool_call_id?: string;
  name?: string;
  metadata?: Record<string, unknown>;
}

export interface AgentConversationView {
  conversation: AgentConversation;
  session: {
    meta: { id: string; title: string; model_used: string };
    messages: AgentConversationMessage[];
  };
  messaging: {
    next_sequence: number;
    events: AgentMessageEvent[];
  };
  swarm?: AgentSwarmSnapshot | null;
  channel?: Channel | null;
  entries?: ChannelEntry[];
  wait_reason?: string | null;
  approvals?: AgentConversationApprovalRequired[];
  pending_messages?: AgentConversationPendingMessage[];
  active_run?: ChannelRunView | null;
  queued_runs?: QueuedRunView[];
  live_turns?: ChannelLiveTurn[];
  pending_actions?: PendingAction[];
}

export interface AgentConversationPendingMessage {
  turn_id: string;
  content: string;
}

interface AgentConversationApprovalBase {
  conversation_id: string;
  agent_id: string;
  turn_id: string;
  prompt_id: string;
}

export interface AgentConversationApprovalRequired extends AgentConversationApprovalBase {
  event_type: 'required';
  tool_name: string;
  tool_input: unknown;
  danger_level: string;
  explanation: string;
  suggested_prefix_rule?: string;
  suggested_exact_rule?: string;
  risk_flags?: string[];
}

export interface AgentConversationApprovalResolved extends AgentConversationApprovalBase {
  event_type: 'resolved';
  choice: string;
}

export type AgentConversationApproval =
  | AgentConversationApprovalRequired
  | AgentConversationApprovalResolved;

export interface AgentSwarmRun {
  id: string;
  goal: string;
  status: 'running' | 'completing' | 'cancelling' | 'completed' | 'cancelled' | 'needs_attention';
  max_messages: number;
  messages_used: number;
  max_turns: number;
  turns_used: number;
  max_hops: number;
  hops_used: number;
  summary: string;
  error: string;
  completion_task_id?: string | null;
  completion_turn_id?: string | null;
}

export interface AgentSwarmSnapshot {
  run: AgentSwarmRun;
  participant_agent_ids: string[];
  messages: Array<{ id: string }>;
}

interface AgentMessageEventBase {
  sequence: number;
  conversation_id: string;
  message_id?: string;
  task_id?: string;
  created_at: string;
}

export type AgentMessageEvent =
  | (AgentMessageEventBase & {
      event_type: 'message_received';
      payload: {
        from?: string;
        kind?: 'request' | 'reply' | 'notification';
        priority?: boolean;
        display_content?: string;
      };
    })
  | (AgentMessageEventBase & {
      event_type: 'message_sent';
      payload: {
        to?: string;
        kind?: 'request' | 'reply' | 'notification';
        priority?: boolean;
      };
    })
  | (AgentMessageEventBase & {
      event_type:
        | 'task_queued'
        | 'task_working'
        | 'task_completed'
        | 'task_failed'
        | 'task_cancelled'
        | 'task_needs_attention';
      payload: {
        error?: string;
        worker_id?: string;
        attempt_count?: number;
      };
    });

export interface AgentConversationSendResult {
  view: AgentConversationView;
  deliveries: Array<{
    message: {
      id: string;
      from_display_name: string;
      to_display_name: string;
      kind: 'request' | 'reply' | 'notification';
    };
    replayed: boolean;
  }>;
}

export const PERMISSION_MODES = [
  'paranoid',
  'standard',
  'developer',
  'permissive',
  'yolo',
] as const;

export const MEMORY_MODES = [
  { value: 0, label: 'Stateless' },
  { value: 1, label: 'Standard' },
  { value: 2, label: 'Deep' },
] as const;
