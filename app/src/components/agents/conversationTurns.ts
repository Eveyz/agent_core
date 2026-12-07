import { canonicalBlocks } from '../../features/chat/canonicalBlocks';
import type { ChatEntry, FrontendMessage, TurnBlock } from '../../features/chat/types';
import {
  appendDeltaToBlocks,
  closeStreamingThinking,
  type AnyBlock,
} from '../../features/chat/utils';
import type { AgentConversationMessage, ChannelEntry } from '../../features/agents/types';

export interface AgentMessageMetadata {
  direction?: 'outbound_request' | 'inbound' | 'inbound_reply';
  message_id?: string;
  from_agent_id?: string;
  from_display_name?: string;
  to_agent_id?: string;
  to_display_name?: string;
  display_content?: string;
  kind?: string;
  priority?: boolean;
}

export function messageMetadata(message: AgentConversationMessage): AgentMessageMetadata | null {
  const value = message.metadata?.agent_messaging;
  if (!value || typeof value !== 'object') return null;
  return value as AgentMessageMetadata;
}

export function isPeerInboundMessage(message: AgentConversationMessage): boolean {
  const direction = messageMetadata(message)?.direction;
  return direction === 'inbound' || direction === 'inbound_reply';
}

export function speechSpeakerKey(item: ConversationRenderItem): string | null {
  switch (item.type) {
    case 'user':
      return 'user';
    case 'turn':
      return `assistant:${item.agentId ?? 'unknown'}`;
    case 'peer': {
      const meta = messageMetadata(item.message);
      return `peer:${meta?.from_agent_id || meta?.from_display_name || 'unknown'}`;
    }
    default:
      return null;
  }
}

export function agentSpeechKey(agentId?: string): string {
  return `assistant:${agentId ?? 'unknown'}`;
}

export function advanceSpeechGroup(
  previous: string | null,
  speakerKey: string | null,
): { isGroupStart: boolean; next: string | null } {
  if (speakerKey == null) {
    return { isGroupStart: false, next: null };
  }
  return { isGroupStart: previous !== speakerKey, next: speakerKey };
}

export function createSpeechGroupCursor(): (speakerKey: string | null) => boolean {
  let previous: string | null = null;
  return (speakerKey: string | null) => {
    const step = advanceSpeechGroup(previous, speakerKey);
    previous = step.next;
    return step.isGroupStart;
  };
}

export type ConversationRenderItem =
  | { type: 'user'; key: string; message: AgentConversationMessage }
  | { type: 'peer'; key: string; message: AgentConversationMessage }
  | { type: 'turn'; key: string; entry: ChatEntry; agentId?: string; runId?: string; error?: string }
  | { type: 'system'; key: string; text: string }
  | {
      type: 'card';
      key: string;
      kind: 'delegation' | 'approval' | 'input';
      title: string;
      body: string;
      author?: string;
    }
  | { type: 'pass_fold'; key: string; count: number; names: string[] };

/** Latest user bubble, skipping system/card lines that follow it. */
export function trailingUserContent(items: ConversationRenderItem[]): string | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item.type === 'user') return item.message.content ?? null;
    if (item.type === 'system' || item.type === 'card' || item.type === 'pass_fold') continue;
    return null;
  }
  return null;
}

export interface OutboundReplyReceipt {
  message_id?: string;
  payload: { to?: string };
}

export interface PlacedOutboundReplies<T extends OutboundReplyReceipt> {
  byTurnKey: Map<string, T[]>;
  leftover: T[];
}

function toFrontendMessage(message: AgentConversationMessage): FrontendMessage {
  return {
    role: message.role,
    content: message.content,
    model: message.model,
    tool_calls: message.tool_calls,
    tool_call_id: message.tool_call_id,
    name: message.name,
    metadata: message.metadata,
  };
}

function turnEntry(id: string, messages: AgentConversationMessage[], streaming: boolean): ChatEntry {
  return {
    id,
    type: 'turn',
    blocks: canonicalBlocks(messages.map(toFrontendMessage)),
    startTime: streaming ? Date.now() : undefined,
    endTime: streaming ? undefined : 1,
  };
}

/** Group a contact session into user bubbles, peer cards, and chat-style agent turns. */
export function groupConversationItems(
  messages: AgentConversationMessage[],
): ConversationRenderItem[] {
  const items: ConversationRenderItem[] = [];
  let turnMessages: AgentConversationMessage[] = [];
  let turnStart = -1;

  const flushTurn = () => {
    if (turnMessages.length === 0) return;
    const entry = turnEntry(`turn-${turnStart}`, turnMessages, false);
    if (entry.blocks && entry.blocks.length > 0) {
      items.push({ type: 'turn', key: `turn-${turnStart}`, entry });
    }
    turnMessages = [];
    turnStart = -1;
  };

  messages.forEach((message, index) => {
    if (isPeerInboundMessage(message)) {
      flushTurn();
      items.push({ type: 'peer', key: `peer-${index}`, message });
      return;
    }
    if (message.role === 'user') {
      flushTurn();
      items.push({ type: 'user', key: `user-${index}`, message });
      return;
    }
    if (message.role === 'assistant' || message.role === 'tool') {
      if (turnStart < 0) turnStart = index;
      turnMessages.push(
        message.role === 'assistant'
          ? { ...message, content: stripTurnOutcomeToken(message.content ?? '') }
          : message,
      );
      return;
    }
    flushTurn();
  });
  flushTurn();
  return items;
}

function entryText(entry: ChannelEntry): string {
  const value = entry.payload?.text;
  return typeof value === 'string' ? value : '';
}

const OUTCOME_TOKENS = new Set([
  'NO_REPLY',
  'NOREPLY',
  'NO_RESPONSE',
  'NORESPONSE',
  'PASS',
  'VERIFIED',
  'CHANGES_REQUESTED',
  'BLOCKED',
  'COMPLETED',
]);

function unwrapOutcomeFences(text: string): string {
  let inner = text.trim();
  if (!inner.startsWith('```')) return inner;
  inner = inner.replace(/^```(?:json|text)?\s*/i, '').trim();
  if (inner.endsWith('```')) {
    inner = inner.slice(0, -3).trim();
  }
  return inner;
}

function normalizeOutcomeToken(line: string): string {
  return line
    .trim()
    .replace(/^[.*!`#()]+|[.*!`#()]+$/g, '')
    .trim()
    .toUpperCase()
    .replace(/[ -]/g, '_');
}

/** Drop machine outcome tokens (COMPLETED, NO_REPLY, VERIFIED, …) from a speaker turn. */
export function stripTurnOutcomeToken(text: string): string {
  return unwrapOutcomeFences(text)
    .split('\n')
    .filter((line) => !OUTCOME_TOKENS.has(normalizeOutcomeToken(line)))
    .join('\n')
    .trim();
}

function entryError(entry: ChannelEntry): string {
  const value = entry.payload?.error;
  return typeof value === 'string' ? value : '';
}

function payloadString(entry: ChannelEntry, key: string): string {
  const value = entry.payload?.[key];
  return typeof value === 'string' ? value : '';
}

function payloadMessages(entry: ChannelEntry): AgentConversationMessage[] {
  const value = entry.payload?.messages;
  if (!Array.isArray(value)) return [];
  return value.flatMap((item) => {
    if (!item || typeof item !== 'object') return [];
    const record = item as Record<string, unknown>;
    if (typeof record.role !== 'string') return [];
    const rawContent = typeof record.content === 'string' ? record.content : '';
    const content = record.role === 'assistant' ? stripTurnOutcomeToken(rawContent) : rawContent;
    return [{
      role: record.role,
      content,
      model: typeof record.model === 'string' ? record.model : undefined,
      tool_calls: Array.isArray(record.tool_calls) ? record.tool_calls as AgentConversationMessage['tool_calls'] : undefined,
      tool_call_id: typeof record.tool_call_id === 'string' ? record.tool_call_id : undefined,
      name: typeof record.name === 'string' ? record.name : undefined,
      metadata: record.metadata && typeof record.metadata === 'object' ? record.metadata as Record<string, unknown> : undefined,
    }];
  });
}

/** Group a Channel timeline into user bubbles, agent turns, cards, and system lines. */
export function groupChannelEntries(entries: ChannelEntry[]): ConversationRenderItem[] {
  const items: ConversationRenderItem[] = [];
  for (const entry of entries) {
    const text = entryText(entry);
    switch (entry.entry_type) {
      case 'user_post':
        items.push({ type: 'user', key: entry.id, message: { role: 'user', content: text } });
        break;
      case 'agent_post': {
        const error = entryError(entry);
        const textBody = stripTurnOutcomeToken(text).trim();
        const content = textBody && textBody !== error ? textBody : '';
        const transcript = payloadMessages(entry);
        const turnMessages = transcript.length > 0
          ? transcript
          : content
            ? [{ role: 'assistant' as const, content }]
            : [];
        const hasVisible = turnMessages.some((message) => {
          if (message.role === 'tool') return true;
          if ((message.tool_calls?.length ?? 0) > 0) return true;
          return Boolean(message.content?.trim());
        });
        if (hasVisible || error) {
          items.push({
            type: 'turn',
            key: entry.id,
            agentId: entry.author,
            runId: entry.run_id ?? undefined,
            error: error || undefined,
            entry: turnEntry(entry.id, turnMessages, false),
          });
        }
        break;
      }
      case 'membership_event':
      case 'run_status':
        if (text.trim()) {
          items.push({ type: 'system', key: entry.id, text });
        }
        break;
      case 'delegation_card':
        items.push({
          type: 'card',
          key: entry.id,
          kind: 'delegation',
          title: payloadString(entry, 'title') || 'Delegation',
          body: text || payloadString(entry, 'goal'),
          author: entry.author,
        });
        break;
      case 'approval_request':
        items.push({
          type: 'card',
          key: entry.id,
          kind: 'approval',
          title: payloadString(entry, 'tool_name') || 'Approval required',
          body: text || payloadString(entry, 'explanation'),
          author: entry.author,
        });
        break;
      case 'input_request':
        items.push({
          type: 'card',
          key: entry.id,
          kind: 'input',
          title: 'Input needed',
          body: text || payloadString(entry, 'prompt'),
          author: entry.author,
        });
        break;
      default:
        if (text.trim()) {
          items.push({ type: 'system', key: entry.id, text });
        }
        break;
    }
  }
  return foldPassItems(items);
}

export function foldPassedTurns(
  turns: Array<{ agent_id: string; status: string }>,
): { count: number; names: string[] } | null {
  const passed = turns.filter((turn) => turn.status === 'passed');
  if (passed.length === 0) return null;
  return { count: passed.length, names: passed.map((turn) => turn.agent_id) };
}

function foldPassItems(items: ConversationRenderItem[]): ConversationRenderItem[] {
  return items;
}

function toolArgRecord(args: unknown): Record<string, unknown> | null {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return args as Record<string, unknown>;
  }
  if (typeof args === 'string') {
    try {
      const parsed = JSON.parse(args) as unknown;
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

export function sendAgentMessageTargets(entry: ChatEntry): string[] {
  return (entry.blocks ?? []).flatMap((block) => {
    if (block.type !== 'tool' || block.name !== 'send_agent_message') return [];
    const to = toolArgRecord(block.args)?.to;
    return typeof to === 'string' && to.trim() ? [to.trim()] : [];
  });
}

function sameContact(left?: string, right?: string): boolean {
  if (!left || !right) return false;
  return left.trim().toLowerCase() === right.trim().toLowerCase();
}

/** Pin each outbound reply receipt under the turn that sent it, not the thread footer. */
export function placeOutboundReplyReceipts<T extends OutboundReplyReceipt>(
  items: ConversationRenderItem[],
  receipts: T[],
): PlacedOutboundReplies<T> {
  const unused = [...receipts];
  const byTurnKey = new Map<string, T[]>();

  const assign = (key: string, receipt: T) => {
    const current = byTurnKey.get(key) ?? [];
    current.push(receipt);
    byTurnKey.set(key, current);
  };

  items.forEach((item, index) => {
    if (item.type !== 'turn') return;
    const targets = sendAgentMessageTargets(item.entry);
    let placed = false;
    for (const target of targets) {
      const matchIndex = unused.findIndex((receipt) => sameContact(receipt.payload.to, target));
      if (matchIndex < 0) continue;
      assign(item.key, unused.splice(matchIndex, 1)[0]);
      placed = true;
    }
    if (placed) return;
    const previous = items[index - 1];
    if (previous?.type === 'peer' && unused.length > 0) {
      assign(item.key, unused.shift()!);
    }
  });

  return { byTurnKey, leftover: unused };
}

export interface LiveConversationTurn {
  turnId: string;
  agentId?: string;
  blocks: TurnBlock[];
  startTime: number;
  endTime?: number;
}

export function createLiveTurn(
  turnId: string,
  startTime = Date.now(),
  agentId?: string,
): LiveConversationTurn {
  return { turnId, agentId, blocks: [], startTime };
}

/** Park the current overlay when a different speaker or turn starts streaming. */
export function shouldParkLiveTurn(
  current: Pick<LiveConversationTurn, 'turnId' | 'agentId' | 'blocks'> | null,
  incoming: { agentId: string; turnId: string },
): boolean {
  if (!current || current.turnId === 'pending' || current.blocks.length === 0) {
    return false;
  }
  if (current.agentId && current.agentId !== incoming.agentId) return true;
  return current.turnId !== incoming.turnId;
}

/** Keep one finished overlay per turn_id so a speaker handoff cannot duplicate it. */
export function appendFinishedLiveTurn(
  previous: LiveConversationTurn[],
  parked: LiveConversationTurn,
): LiveConversationTurn[] {
  if (previous.some((turn) => turn.turnId === parked.turnId)) return previous;
  return [...previous, parked];
}

export type OverlayEvent = { agentId: string; turnId: string; event: unknown };

export type ConversationOverlay = {
  live: LiveConversationTurn | null;
  parked: LiveConversationTurn[];
  queued: OverlayEvent[];
};

function sameOverlayTurn(
  current: LiveConversationTurn | null,
  incoming: { agentId: string; turnId: string },
): boolean {
  return Boolean(
    current &&
      (current.turnId === 'pending' || current.turnId === incoming.turnId) &&
      (!current.agentId || current.agentId === incoming.agentId),
  );
}

function applyOneOverlayEvent(
  state: ConversationOverlay,
  incoming: OverlayEvent,
): ConversationOverlay {
  const parkedIndex = state.parked.findIndex((turn) => turn.turnId === incoming.turnId);
  if (parkedIndex >= 0) {
    const parked = [...state.parked];
    parked[parkedIndex] = applyConversationAgentEvent(parked[parkedIndex], incoming.event);
    return { ...state, parked };
  }

  const live = state.live;
  if (
    live &&
    live.turnId !== 'pending' &&
    live.blocks.length > 0 &&
    live.agentId &&
    live.agentId !== incoming.agentId &&
    !live.endTime
  ) {
    return { ...state, queued: [...state.queued, incoming] };
  }

  let parked = state.parked;
  let nextLive = live;
  if (live && shouldParkLiveTurn(live, incoming)) {
    parked = appendFinishedLiveTurn(parked, live);
    nextLive = createLiveTurn(incoming.turnId, Date.now(), incoming.agentId);
  } else if (sameOverlayTurn(live, incoming) && live) {
    nextLive = { ...live, agentId: incoming.agentId, turnId: incoming.turnId };
  } else {
    nextLive = createLiveTurn(incoming.turnId, Date.now(), incoming.agentId);
  }
  return {
    live: applyConversationAgentEvent(nextLive, incoming.event),
    parked,
    queued: state.queued,
  };
}

/** Apply a stream event. Hold the next speaker until the current turn ends. */
export function applyOverlayEvent(
  state: ConversationOverlay,
  incoming: OverlayEvent,
): ConversationOverlay {
  let next = applyOneOverlayEvent(state, incoming);
  while (next.live?.endTime && next.queued.length > 0) {
    const [queued, ...rest] = next.queued;
    next = applyOneOverlayEvent({ ...next, queued: rest }, queued);
  }
  return next;
}

/**
 * Apply a stream event onto a list of concurrent active turns (used when
 * multiple read-only teammates stream in parallel within one Channel wave).
 */
export function applyConcurrentOverlayEvent(
  turns: LiveConversationTurn[],
  incoming: OverlayEvent,
): LiveConversationTurn[] {
  const index = turns.findIndex(
    (candidate) =>
      candidate.turnId === incoming.turnId && candidate.agentId === incoming.agentId,
  );
  const base =
    index >= 0
      ? turns[index]
      : createLiveTurn(incoming.turnId, Date.now(), incoming.agentId);
  const updated = applyConversationAgentEvent(base, incoming.event);
  if (index >= 0) {
    const copy = [...turns];
    copy[index] = updated;
    return copy;
  }
  return [...turns, updated];
}

/** Keep a parked overlay only while the timeline post is still missing its tools. */
export function parkedTurnsStillNeeded(
  parked: LiveConversationTurn[],
  items: ConversationRenderItem[],
): LiveConversationTurn[] {
  return parked.filter((turn) => {
    const matches = items.filter((item) => item.type === 'turn' && item.agentId === turn.agentId);
    const timeline = matches[matches.length - 1];
    if (!timeline || timeline.type !== 'turn') return true;
    const overlayHasTool = turn.blocks.some((block) => block.type === 'tool');
    const timelineHasTool = (timeline.entry.blocks ?? []).some((block) => block.type === 'tool');
    return overlayHasTool && !timelineHasTool;
  });
}

const liveTurnEntryCache = new WeakMap<LiveConversationTurn, ChatEntry>();

export function liveTurnEntry(turn: LiveConversationTurn): ChatEntry {
  const cached = liveTurnEntryCache.get(turn);
  if (cached) return cached;

  const blocks = cloneBlocks(turn.blocks);
  for (let index = blocks.length - 1; index >= 0; index -= 1) {
    const block = blocks[index];
    if (block.type !== 'assistant') continue;
    const stripped = stripTurnOutcomeToken(block.text);
    if (stripped) {
      blocks[index] = { ...block, text: stripped };
    } else {
      blocks.splice(index, 1);
    }
  }
  const entry: ChatEntry = {
    id: `live-${turn.turnId}`,
    type: 'turn',
    blocks,
    startTime: turn.startTime,
    endTime: turn.endTime,
  };
  liveTurnEntryCache.set(turn, entry);
  return entry;
}

type UnwrappedEvent = { type: string; payload: Record<string, unknown> };

function unwrapEvent(event: unknown): UnwrappedEvent | null {
  if (typeof event === 'string') return { type: event, payload: {} };
  if (!event || typeof event !== 'object') return null;
  const record = event as Record<string, unknown>;
  const keys = Object.keys(record);
  if (keys.length === 1) {
    const type = keys[0];
    const payload = record[type];
    if (payload && typeof payload === 'object' && !Array.isArray(payload)) {
      return { type, payload: payload as Record<string, unknown> };
    }
    return { type, payload: {} };
  }
  if (typeof record.event === 'string') {
    return { type: record.event, payload: record };
  }
  return null;
}

function deltaPayload(delta: unknown): { Text?: string; Thinking?: string } | null {
  if (!delta || typeof delta !== 'object') return null;
  const record = delta as Record<string, unknown>;
  if (typeof record.Text === 'string') return { Text: record.Text };
  if (typeof record.Thinking === 'string') return { Thinking: record.Thinking };
  if (typeof record.text === 'string') return { Text: record.text };
  if (typeof record.thinking === 'string') return { Thinking: record.thinking };
  return null;
}

function cloneBlocks(blocks: TurnBlock[]): TurnBlock[] {
  return blocks.map((block) => ({ ...block }));
}

function pushToolStart(blocks: AnyBlock[], callId: string, name: string, args?: unknown): void {
  closeStreamingThinking(blocks);
  const existing = blocks.find((block) => block.type === 'tool' && block.call_id === callId);
  if (existing && existing.type === 'tool') {
    existing.name = name;
    existing.args = args ?? existing.args;
    existing.active = true;
    existing.is_error = false;
    existing.phase = 'running';
    existing.startTime ??= Date.now();
    return;
  }
  blocks.push({
    type: 'tool',
    call_id: callId,
    name,
    args,
    result: '',
    active: true,
    is_error: false,
    startTime: Date.now(),
    phase: 'running',
  });
}

const MAX_LIVE_TOOL_RESULT_CHARS = 65_536;

function capToolPartialResult(partial: string): string {
  if (partial.length <= MAX_LIVE_TOOL_RESULT_CHARS) return partial;
  const head = partial.slice(0, 16_384);
  const tail = partial.slice(partial.length - 45_056);
  const omitted = partial.length - head.length - tail.length;
  return `${head}\n... [${omitted.toLocaleString()} chars omitted during streaming] ...\n${tail}`;
}

function findMatchingToolBlock(blocks: AnyBlock[], callId: string): Extract<AnyBlock, { type: 'tool' }> | undefined {
  for (let i = blocks.length - 1; i >= 0; i -= 1) {
    const block = blocks[i];
    if (block.type === 'tool' && (callId ? block.call_id === callId : block.active)) {
      return block;
    }
  }
  return undefined;
}

function applyToolEnd(
  blocks: AnyBlock[],
  callId: string,
  name: string,
  result: string,
  isError: boolean,
): void {
  const existing = findMatchingToolBlock(blocks, callId);
  if (existing) {
    existing.result = result;
    existing.active = false;
    existing.is_error = isError;
    existing.endTime = Date.now();
    existing.phase = undefined;
    if (name) existing.name = name;
    return;
  }
  blocks.push({
    type: 'tool',
    call_id: callId || `tool-${blocks.length}`,
    name: name || 'tool',
    result,
    active: false,
    is_error: isError,
    endTime: Date.now(),
  });
}

function finalizeBlocks(blocks: AnyBlock[]): void {
  for (const block of blocks) {
    if ('isStreaming' in block && block.isStreaming) {
      block.isStreaming = false;
      if (block.type === 'thinking') block.endTime = Date.now();
    }
    if (block.type === 'tool' && block.active) {
      block.active = false;
      block.endTime ??= Date.now();
    }
  }
}

/** Apply a custom-agent / subagent stream event onto the in-progress contact turn. */
export function applyConversationAgentEvent(
  turn: LiveConversationTurn,
  event: unknown,
): LiveConversationTurn {
  const unwrapped = unwrapEvent(event);
  if (!unwrapped) return turn;

  const next: LiveConversationTurn = {
    ...turn,
    blocks: cloneBlocks(turn.blocks),
  };
  const { type, payload } = unwrapped;
  const blocks = next.blocks as AnyBlock[];

  switch (type) {
    case 'SubagentStart':
    case 'AgentStart':
      return next;
    case 'SubagentMessageUpdate':
    case 'MessageUpdate': {
      const messageId = typeof payload.message_id === 'string' ? payload.message_id : undefined;
      const delta = deltaPayload(payload.delta);
      if (delta) appendDeltaToBlocks(blocks, delta, messageId);
      break;
    }
    case 'SubagentToolStart':
    case 'ToolExecutionStart': {
      const callId = String(payload.tool_call_id ?? payload.call_id ?? '');
      const name = String(payload.tool_name ?? payload.name ?? 'tool');
      pushToolStart(blocks, callId, name, payload.args);
      break;
    }
    case 'ToolExecutionUpdate':
    case 'SubagentToolUpdate': {
      const callId = String(payload.tool_call_id ?? payload.call_id ?? '');
      const partial = capToolPartialResult(String(payload.partial_result ?? payload.partial ?? ''));
      const tool = findMatchingToolBlock(blocks, callId);
      if (tool) tool.result = partial;
      break;
    }
    case 'SubagentToolEnd':
    case 'ToolExecutionEnd': {
      applyToolEnd(
        blocks,
        String(payload.tool_call_id ?? payload.call_id ?? ''),
        String(payload.tool_name ?? payload.name ?? 'tool'),
        String(payload.result ?? ''),
        Boolean(payload.is_error),
      );
      break;
    }
    case 'SubagentEnd':
    case 'AgentEnd':
    case 'Aborted':
      finalizeBlocks(blocks);
      next.endTime = Date.now();
      break;
    default:
      break;
  }

  return next;
}

export function conversationEventIsTerminal(event: unknown): boolean {
  const unwrapped = unwrapEvent(event);
  return unwrapped?.type === 'SubagentEnd'
    || unwrapped?.type === 'AgentEnd'
    || unwrapped?.type === 'Aborted';
}

/** Keep the streaming overlay for the whole run. Drop it after the run ends. */
export function shouldClearLiveTurn(args: {
  liveTurn: Pick<LiveConversationTurn, 'endTime'> | null;
  runActive: boolean;
}): boolean {
  if (!args.liveTurn) return false;
  if (!args.liveTurn.endTime) return false;
  return !args.runActive;
}

export function overlayHidesTimelineTurn(
  item: ConversationRenderItem,
  liveTurn: Pick<LiveConversationTurn, 'agentId' | 'endTime'> | null,
  activeRunId?: string,
): boolean {
  if (item.type !== 'turn' || !item.agentId || !liveTurn?.agentId) {
    return false;
  }
  if (liveTurn.endTime) return false;
  if (item.agentId !== liveTurn.agentId) return false;
  if (!activeRunId || !item.runId) return false;
  return item.runId === activeRunId;
}
