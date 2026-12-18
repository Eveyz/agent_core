
import type {
  PendingImage,
  AgentMentionPayload,
  WorkflowMentionPayload,
} from '../../components/chat/imageAttachments';

export interface FrontendMessage {
  role: string;
  content: string;
  model?: string;
  tool_calls?: any[];
  tool_call_id?: string;
  name?: string;
  prompt_id?: string;
  metadata?: Record<string, any>;
  images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
}

export interface FrontendPrompt {
  id: string;
  session_id: string;
  turn_index: number;
  model: string;
  status: string;
  token_usage: Record<string, unknown>;
  started_at: string | null;
  ended_at: string | null;
  created_at: string;
  messages: FrontendMessage[];
}

export interface SteerMessage {
  steerId: string;
  text: string;
  status: 'pending' | 'injected';
  timestamp: number;
}

export interface QueuedMessage {
  id: string;
  text: string;
  images?: PendingImage[];
  agentMentions?: AgentMentionPayload[];
  workflowMentions?: WorkflowMentionPayload[];
  createdAt: number;
}

export interface TodoItem {
  id: string;
  description: string;
  status: 'pending' | 'in_progress' | 'completed' | 'blocked';
}

export type PlanLifecycleStatus = 'active' | 'parked' | 'finished' | 'cancelled';

export interface PlanDetail {
  id: string;
  title: string;
  status: PlanLifecycleStatus | string;
  source_prompt_id?: string | null;
  updated_at: string;
  items: TodoItem[];
}

export interface ParkedPlan {
  id: string;
  title: string;
  completed: number;
  total: number;
  updated_at: string;
  source_prompt_id?: string | null;
}

export interface PlansState {
  items: TodoItem[];
  parked: ParkedPlan[];
  activePlanId: string | null;
  activePlanTitle: string | null;
}

export interface ClarificationOption {
  id: string;
  label: string;
}

export interface ClarificationQuestion {
  id: string;
  prompt: string;
  allow_multiple?: boolean;
  options: ClarificationOption[];
}

export type ClarificationAnswers = Record<string, string[]>;

export interface NoticeBlock {
  type: 'notice';
  text: string;
  code?: string;
  severity?: string;
  recoverable?: boolean;
  strategy?: string;
  tokens_before?: number;
  tokens_after?: number;
}

export type TurnBlock =
  | { type: 'assistant'; text: string; isStreaming: boolean; message_id?: string; _retryPartial?: boolean }
  | {
      type: 'thinking';
      text: string;
      isStreaming: boolean;
      message_id?: string;
      startTime?: number;
      endTime?: number;
      _inlineThinkOpen?: boolean;
      _retryPartial?: boolean;
    }
  | { type: 'tool'; call_id: string; name: string; args?: unknown; result: string; active: boolean; is_error: boolean; startTime?: number; endTime?: number; phase?: 'preparing' | 'running'; stream_index?: number; hint_path?: string }
  | {
      type: 'approval';
      prompt_id: string;
      tool_name: string;
      tool_input: unknown;
      danger_level: string;
      explanation: string;
      status: 'pending' | 'approved' | 'denied';
      suggested_prefix_rule?: string;
      suggested_exact_rule?: string;
      risk_flags?: string[];
      subagent_id?: string;
      subagent_name?: string;
    }
  | {
      type: 'clarification';
      prompt_id: string;
      title?: string;
      questions: ClarificationQuestion[];
      status: 'pending' | 'answered' | 'cancelled';
      answers?: ClarificationAnswers;
    }
  | { type: 'error'; text: string }
  | NoticeBlock
  | { type: 'subagent_ref'; subagent_id: string; parent_call_id?: string };

/** Same shape as TurnBlock, minus nested `subagent_ref` (subagents don't spawn further). */
export type SubagentBlock =
  | { type: 'assistant'; text: string; isStreaming: boolean; message_id?: string; _retryPartial?: boolean }
  | {
      type: 'thinking';
      text: string;
      isStreaming: boolean;
      message_id?: string;
      startTime?: number;
      endTime?: number;
      _inlineThinkOpen?: boolean;
      _retryPartial?: boolean;
    }
  | { type: 'tool'; call_id: string; name: string; args?: unknown; result: string; active: boolean; is_error: boolean; startTime?: number; endTime?: number; phase?: 'preparing' | 'running'; stream_index?: number; hint_path?: string }
  | {
      type: 'approval';
      prompt_id: string;
      tool_name: string;
      tool_input: unknown;
      danger_level: string;
      explanation: string;
      status: 'pending' | 'approved' | 'denied';
      suggested_prefix_rule?: string;
      suggested_exact_rule?: string;
      risk_flags?: string[];
      subagent_id?: string;
      subagent_name?: string;
    }
  | {
      type: 'clarification';
      prompt_id: string;
      title?: string;
      questions: ClarificationQuestion[];
      status: 'pending' | 'answered' | 'cancelled';
      answers?: ClarificationAnswers;
    }
  | { type: 'error'; text: string }
  | NoticeBlock;

export interface SubagentEntry {
  id: string;
  role_name?: string;
  task: string;
  status: 'working' | 'done' | 'error';
  iterations_used?: number;
  blocks: SubagentBlock[];
  startTime: number;
  endTime?: number;
}

export interface ChatEntry {
  id: string;
  type: 'user' | 'turn';
  turnId?: string;
  turnIds?: string[];
  turnIndex?: number;
  promptId?: string;
  text?: string;
  /** Optimistic / restored image thumbnails for user messages. */
  images?: {
    id: string;
    previewUrl: string;
    mimeType: string;
    path?: string;
    url?: string;
    sha256?: string;
  }[];
  /** Model that was active when this prompt was submitted. Per-prompt, not
   * the global currently-selected model. Falls back to the global model for
   * entries created before this field existed. */
  model?: string;
  blocks?: TurnBlock[];
  startTime?: number;
  endTime?: number;
  /** Client timestamp stamped when a live user/steer message is sent (scopes entry animation). */
  createdAt?: number;
  subagentIds?: string[];
  cacheHitRate?: number;
  tokensPerSec?: number;
  outputTokens?: number;
  generationMs?: number;
  /** Client epoch ms when the active streaming model call received its first output delta. */
  streamStartedAt?: number;
  /** Message ID of the active streaming model call (scopes live speed estimation). */
  streamMessageId?: string;
  /** True when this user entry is a steering message (mid-run injection). */
  isSteer?: boolean;
  /** Steer message id (matches backend steer_id). */
  steerId?: string;
  /** Lifecycle status of a steer entry. */
  steerStatus?: 'pending' | 'injected';
  /** True when the prompt that spawned this turn was interrupted by a crash / restart. */
  interrupted?: boolean;
}

export interface SkillManifest {
  name: string;
  description: string;
  version?: string;
  triggers?: string[];
  tags?: string[];
  [key: string]: unknown;
}

export interface BtwEntry {
  id: string;
  question: string;
  answer: string;
  isStreaming: boolean;
  startTime: number;
  endTime?: number;
}



export interface PromptHeader {
  id: string;
  session_id: string;
  turn_index: number;
  model: string;
  status: string;
  started_at: string | null;
  ended_at: string | null;
  created_at: string;
  user_preview: string;
}

export interface ChatState {
  // ── Per-session state (maps keyed by sessionId) ──
  entries: Record<string, ChatEntry[]>;
  processing: Record<string, boolean>;
  subagents: Record<string, Record<string, SubagentEntry>>;
  runId: Record<string, string | null>;
  /** Most recent run, retained after completion for exact context-usage queries. */
  lastRunId: Record<string, string | null>;
  runState: Record<string, RunState | null>;
  /** Incremented when the model window is compacted so usage UI refreshes immediately. */
  contextUsageRevision: Record<string, number>;
  todo: Record<string, TodoItem[]>;
  parkedPlans: Record<string, ParkedPlan[]>;
  /** Full plan history (active/parked/finished/cancelled) for Overview. */
  plans: Record<string, PlanDetail[]>;
  activePlanId: Record<string, string | null>;
  activePlanTitle: Record<string, string | null>;
  steerQueue: Record<string, SteerMessage[]>;
  /** Follow-up messages queued while a run is active; FIFO drained on clean completion. */
  queuedMessages: Record<string, QueuedMessage[]>;
  /** Id of the queued message currently open for inline edit (pauses auto-drain for that item). */
  editingQueuedMessageId?: Record<string, string | null>;
  /** Monotonic counter incremented ONLY on clean `run_completed` (drives FIFO queue auto-drain). */
  completedRunNonce?: Record<string, number>;
  /** Monotonic counter incremented on any backend terminal event (`run_completed`/`run_cancelled`/`run_failed`). */
  terminalRunNonce?: Record<string, number>;
  allPrompts: Record<string, FrontendPrompt[]>;
  /** Lightweight headers for ALL persisted prompts (used by Overview without loading old messages). */
  promptHeaders?: Record<string, PromptHeader[]>;
  /** True when SQLite still has older prompts before `oldestTurnIndex[sid]`. */
  hasMorePrompts?: Record<string, boolean>;
  /** Keyset pagination cursor: lowest persisted `turn_index` loaded in `allPrompts[sid]`. */
  oldestTurnIndex?: Record<string, number | null>;
  /** True while an older page is being fetched from SQLite. */
  loadingOlderPrompts?: Record<string, boolean>;
  visiblePromptsCount: Record<string, number>;
  /** Incremented ONLY on structural changes (turns/tools/approvals/subagents/lifecycle), never on text streaming deltas. */
  structureRevision?: Record<string, number>;
  _resumedFromBackend: Record<string, boolean>;
  goal: Record<string, string | null>;
  goalCompleted: Record<string, boolean>;
  viewingSubagentPath: Record<string, { id: string; name: string }[]>;
  btwEntries: Record<string, BtwEntry[]>;

  isResuming: Record<string, boolean>;
  /** turn_id for the event currently being processed, keyed by sessionId */
  _pendingTurnId: Record<string, string | undefined>;

  // ── Global / cross-session routing ──
  runIdToSessionId: Record<string, string>;
  lastSeqByRun: Record<string, number>;
  skillsCache: {
    skills: SkillManifest[];
    loadedAt: number;
    scopeKey: string;
  } | null;
  resyncingByRun: Record<string, boolean>;
  pendingGapByRun: Record<string, { fromSeq: number; toSeq: number }>;
  _sessionLruOrder?: string[];
}

export interface DeltaPayload {
  Text?: string;
  Thinking?: string;
}

export type RunEventType =
  | 'run_created' | 'run_started' | 'run_paused' | 'run_resumed'
  | 'run_completed' | 'run_cancelled' | 'run_failed'
  | 'state_changed'
  | 'turn_started' | 'turn_ended'
  | 'model_call_started' | 'model_streaming' | 'model_call_ended'
  | 'message_start' | 'message_update' | 'message_end' | 'message_interrupted'
  | 'tool_preparing' | 'tool_started' | 'tool_update' | 'tool_ended'
  | 'approval_required' | 'approval_resolved' | 'input_requested' | 'input_resolved'
  | 'context_compacted' | 'error'
  | 'notice'
  | 'subagent_started' | 'subagent_ended'
  | 'process_spawned' | 'process_killed'
  | 'todo_updated'
  | 'cache_info' | 'cache_summary'
  | 'generation_metrics'
  | 'steer_queued'
  | 'steer_injected'
  | 'steer_cancelled'
  | 'steer_failed'
  | 'goal_set'
  | 'goal_completed'
  | 'goal_cleared';

export interface RunEventPayload {
  event: RunEventType;
  seq?: number;
  event_id?: string;
  run_id?: string;
  turn_id?: string;
  parent_call_id?: string;
  id?: string;
  session_id?: string;
  final_text?: string;
  reason?: string;
  from?: string;
  to?: string;
  index?: number;
  delta?: DeltaPayload;
  message_id?: string;
  text?: string;
  tool_count?: number;
  message?: { role: string; content?: string } | string;
  partial_message?: { role: string; content?: string } | null;
  call_id?: string;
  name?: string;
  args?: unknown;
  partial?: string;
  result?: string;
  is_error?: boolean;
  hint_path?: string;
  prompt_id?: string;
  tool_name?: string;
  tool_input?: unknown;
  danger_level?: string;
  explanation?: string;
  suggested_prefix_rule?: string;
  suggested_exact_rule?: string;
  risk_flags?: string[];
  title?: string;
  questions?: ClarificationQuestion[];
  answers?: ClarificationAnswers;
  question?: string;
  error?: string;
  summary?: string;
  strategy?: string;
  tokens_before?: number;
  tokens_after?: number;
  code?: string;
  severity?: string;
  recoverable?: boolean;
  choice?: string;
  subagent_id?: string;
  role_name?: string;
  task?: string;
  success?: boolean;
  iterations_used?: number;
  child_id?: string;
  label?: string;
  items?: { id: string; description: string; status: string }[];
  parked?: ParkedPlan[];
  plans?: PlanDetail[];
  active_plan_id?: string | null;
  active_plan_title?: string | null;
  hit_tokens?: number;
  miss_tokens?: number;
  hit_rate?: number;
  status?: { kind: 'rate' | 'prefix_drifted' | 'idle_expired'; hit_rate?: number };
  // Steering event fields
  steer_id?: string;
  queue_depth?: number;
  goal?: string;
  // CacheSummary fields
  total_turns?: number;
  total_hit_tokens?: number;
  total_miss_tokens?: number;
  turns_with_hits?: number;
  cumulative_hit_rate?: number;
  // GenerationMetrics fields
  output_tokens?: number;
  duration_ms?: number;
  tokens_per_sec?: number;
  /** Internal marker for synthetic delta flushes coalesced from liveStreamStore. */
  _isCoalescedFlush?: boolean;
}

export type RunState = 'created' | 'running' | 'awaiting_approval' | 'awaiting_input' | 'paused' | 'completed' | 'cancelled' | 'failed';
