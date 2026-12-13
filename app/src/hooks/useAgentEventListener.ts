import { useEffect } from 'react';
import { useStore } from 'react-redux';
import { listen } from '@tauri-apps/api/event';
import type { RootState, AppDispatch } from '../store';
import { useAppDispatch } from './useAppDispatch';
import { agentEventsBatch, btwDelta, btwDone, btwError } from '../features/chat/chatSlice';
import { getActiveTurn } from '../features/chat/eventHandlers';
import {
  hasAppliedEventId,
  markAppliedEventId,
  hasPendingThinkBuffer,
} from '../features/chat/streamBookkeeping';
import { liveStreamStore, type LiveStreamKind } from '../features/chat/liveStreamStore';
import type { AnyBlock } from '../features/chat/utils';
import type { RunEventPayload } from '../features/chat/types';

export function flushRunLiveStreamsToRedux(dispatch: AppDispatch, runId: string | null | undefined): void {
  if (!runId) return;
  const flushed = liveStreamStore.consumeRunSilent(runId);
  if (flushed.length > 0) {
    dispatch(agentEventsBatch(flushed as unknown as Array<Record<string, unknown>>));
  }
}

export function flushSessionLiveStreamsToRedux(
  dispatch: AppDispatch,
  sessionId: string | null | undefined,
): void {
  if (!sessionId) return;
  const flushed = liveStreamStore.consumeSessionSilent(sessionId);
  if (flushed.length > 0) {
    dispatch(agentEventsBatch(flushed as unknown as Array<Record<string, unknown>>));
  }
}

function parseRawEvent(payload: string | Record<string, unknown>): Record<string, unknown> | null {
  if (typeof payload === 'string') {
    try {
      const parsed = JSON.parse(payload);
      return parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : null;
    } catch {
      return null;
    }
  }
  return payload && typeof payload === 'object' ? payload : null;
}

function canFastPathIntoBlock(
  blocks: AnyBlock[] | undefined,
  messageId: string,
  kind: LiveStreamKind,
): boolean {
  if (!blocks || blocks.length === 0) return false;
  let hasTargetStreamingBlock = false;
  for (let i = blocks.length - 1; i >= 0; i--) {
    const b = blocks[i];
    if (
      b.type === 'notice' &&
      (b.recoverable || b.code === 'model_retry' || b.code === 'model_stream_retry')
    ) {
      return false;
    }
    if ((b.type === 'thinking' || b.type === 'assistant') && b._retryPartial && b.message_id !== messageId) {
      return false;
    }
    if (b.type === 'thinking' && b.isStreaming && b.message_id === messageId) {
      if (kind === 'assistant') {
        // First text token after streaming thinking must close thinking in Redux.
        return false;
      }
      if (b.text.trim().length > 0) {
        hasTargetStreamingBlock = true;
      }
    }
    if (
      b.type === 'assistant' &&
      b.isStreaming &&
      b.message_id === messageId &&
      kind === 'assistant' &&
      b.text.trim().length > 0
    ) {
      hasTargetStreamingBlock = true;
    }
  }
  return hasTargetStreamingBlock;
}

/**
 * Pure frame router (exported for unit tests).
 *
 * Splits an incoming frame's raw events into:
 * 1. Eligible continuation text/thinking deltas → appended directly into
 *    `liveStreamStore` (O(1), notifies only the single mounted leaf block,
 *    zero Redux dispatches / Immer clones / parent or sidebar re-renders).
 * 2. Structural / first-delta / tag-boundary events → flushed atomically to
 *    Redux via `agentEventsBatch`, with any buffered live deltas for that run
 *    prepended right before the structural event.
 */
export function routeAgentEventFrame(
  rawEvents: Array<string | Record<string, unknown>>,
  getState: () => RootState,
  dispatch: AppDispatch,
): void {
  if (rawEvents.length === 0) return;

  const state = getState();
  const reduxBatch: Array<Record<string, unknown>> = [];
  const runsQueuedForRedux = new Set<string>();

  const flushRunIntoReduxBatch = (runId: string) => {
    const flushed = liveStreamStore.consumeRunSilent(runId);
    for (let i = 0; i < flushed.length; i++) {
      reduxBatch.push(flushed[i] as unknown as Record<string, unknown>);
    }
  };

  for (let i = 0; i < rawEvents.length; i++) {
    const raw = parseRawEvent(rawEvents[i]);
    if (!raw || typeof raw.event !== 'string') continue;

    const ev = raw as unknown as RunEventPayload;
    const runId = ev.run_id;
    if (!runId) continue;

    // Fast-path eligibility check for pure continuation text/thinking deltas.
    const isStreamEvent = ev.event === 'model_streaming' || ev.event === 'message_update';
    if (
      isStreamEvent &&
      !runsQueuedForRedux.has(runId) &&
      typeof ev.message_id === 'string' &&
      ev.message_id.length > 0 &&
      !state.chat.pendingGapByRun[runId]
    ) {
      const sessionId = ev.session_id ?? state.chat.runIdToSessionId[runId] ?? null;
      const delta = ev.delta;
      const hasText = typeof delta?.Text === 'string' && delta.Text.length > 0;
      const hasThinking = typeof delta?.Thinking === 'string' && delta.Thinking.length > 0;

      if (sessionId && hasText !== hasThinking) {
        const kind: LiveStreamKind = hasThinking ? 'thinking' : 'assistant';
        const chunk = (hasThinking ? delta!.Thinking! : delta!.Text!) as string;
        const thinkKey = ev.subagent_id ? ev.message_id : ev.message_id;
        // Any `<` in assistant Text may open/close inline `<think>` tags — route to Redux state machine.
        const safeTextChunk =
          kind === 'thinking' ||
          (!chunk.includes('<') && !hasPendingThinkBuffer(sessionId, thinkKey));

        if (safeTextChunk) {
          if (ev.event_id && hasAppliedEventId(runId, ev.event_id)) {
            continue;
          }

          let seqContiguous = true;
          if (typeof ev.seq === 'number') {
            const reduxSeq = state.chat.lastSeqByRun[runId];
            const liveSeq = liveStreamStore.getLastSeq(runId);
            const prevSeq =
              reduxSeq !== undefined && liveSeq !== undefined
                ? Math.max(reduxSeq, liveSeq)
                : (liveSeq ?? reduxSeq);
            if (prevSeq !== undefined && ev.seq <= prevSeq) {
              continue; // already applied
            }
            seqContiguous = prevSeq !== undefined && ev.seq === prevSeq + 1;
          }

          if (seqContiguous) {
            let blockReady = false;
            if (ev.subagent_id) {
              const sa = state.chat.subagents[sessionId]?.[ev.subagent_id];
              blockReady = Boolean(sa && canFastPathIntoBlock(sa.blocks, ev.message_id, kind));
            } else {
              const turn = getActiveTurn(state.chat, sessionId);
              blockReady = Boolean(
                turn &&
                  turn.type === 'turn' &&
                  turn.streamStartedAt !== undefined &&
                  canFastPathIntoBlock(turn.blocks, ev.message_id, kind),
              );
            }

            if (blockReady) {
              if (ev.event_id) {
                markAppliedEventId(runId, ev.event_id);
              }
              liveStreamStore.append({
                runId,
                sessionId,
                turnId: ev.turn_id,
                subagentId: ev.subagent_id,
                messageId: ev.message_id,
                kind,
                chunk,
                seq: ev.seq,
              });
              continue;
            }
          }
        }
      }
    }

    // Structural / boundary / first-delta event: flush any buffered live text
    // for this run into the same Redux batch first so ordering is exact.
    if (liveStreamStore.hasPendingForRun(runId)) {
      flushRunIntoReduxBatch(runId);
    }
    runsQueuedForRedux.add(runId);

    // Track activity for TurnFooter idle hint even on Redux-routed deltas.
    if (isStreamEvent) {
      const sessionId = ev.session_id ?? state.chat.runIdToSessionId[runId];
      if (sessionId) liveStreamStore.touchActivity(sessionId);
    }

    reduxBatch.push(raw);
  }

  if (reduxBatch.length > 0) {
    dispatch(agentEventsBatch(reduxBatch));
  }
}

/**
 * Subscribe to the backend `agent-event-batch`, `agent-event`, and `btw-event`
 * streams and route updates coalesced to at most one frame pass per rAF.
 */
export function useAgentEventListener(): void {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  useEffect(() => {
    let isMounted = true;
    let unlistenSingle: (() => void) | undefined;
    let unlistenBatch: (() => void) | undefined;
    let btwUnlisten: (() => void) | undefined;
    let buffer: Array<string | Record<string, unknown>> = [];
    // Coalesce high-frequency /btw text deltas per (sessionId, btwId) per frame.
    let btwDeltaBuffer = new Map<string, { sessionId: string; id: string; text: string }>();
    let rafId: number | null = null;

    const flush = (): void => {
      rafId = null;
      if (!isMounted) return;
      if (buffer.length > 0) {
        const batch = buffer;
        buffer = [];
        routeAgentEventFrame(batch, () => store.getState(), dispatch);
      }
      if (btwDeltaBuffer.size > 0) {
        const pending = btwDeltaBuffer;
        btwDeltaBuffer = new Map();
        for (const item of pending.values()) {
          dispatch(btwDelta(item));
        }
      }
    };

    const scheduleFlush = (): void => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(flush);
    };

    const setupListener = async (): Promise<void> => {
      const batchFn = await listen<unknown>('agent-event-batch', (event) => {
        if (!isMounted) return;
        const payload = event.payload;
        if (Array.isArray(payload)) {
          for (let i = 0; i < payload.length; i++) {
            buffer.push(payload[i] as string | Record<string, unknown>);
          }
          if (payload.length > 0) scheduleFlush();
        } else if (payload) {
          buffer.push(payload as string | Record<string, unknown>);
          scheduleFlush();
        }
      });
      if (!isMounted) {
        batchFn();
      } else {
        unlistenBatch = batchFn;
      }

      const fn = await listen<unknown>('agent-event', (event) => {
        if (!isMounted) return;
        buffer.push(event.payload as string | Record<string, unknown>);
        scheduleFlush();
      });
      if (!isMounted) {
        fn();
      } else {
        unlistenSingle = fn;
      }

      const btwFn = await listen<{ btw_id: string; event_type: string; text: string; session_id?: string }>('btw-event', (event) => {
        if (!isMounted) return;
        const e = event.payload;
        if (!e || !e.session_id) return;
        const sessionId = e.session_id;
        if (e.event_type === 'delta') {
          const key = `${sessionId}\0${e.btw_id}`;
          const existing = btwDeltaBuffer.get(key);
          if (existing) {
            existing.text += e.text;
          } else {
            btwDeltaBuffer.set(key, { sessionId, id: e.btw_id, text: e.text });
          }
          scheduleFlush();
        } else if (e.event_type === 'done') {
          flush();
          dispatch(btwDone({ sessionId, id: e.btw_id }));
        } else if (e.event_type === 'error') {
          flush();
          dispatch(btwError({ sessionId, id: e.btw_id, text: e.text }));
        }
      });
      if (!isMounted) {
        btwFn();
      } else {
        btwUnlisten = btwFn;
      }
    };

    void setupListener();

    return () => {
      isMounted = false;
      if (rafId !== null) cancelAnimationFrame(rafId);
      rafId = null;
      if (buffer.length > 0) {
        routeAgentEventFrame(buffer, () => store.getState(), dispatch);
        buffer = [];
      }
      if (btwDeltaBuffer.size > 0) {
        for (const item of btwDeltaBuffer.values()) {
          dispatch(btwDelta(item));
        }
        btwDeltaBuffer.clear();
      }
      if (unlistenBatch) unlistenBatch();
      if (unlistenSingle) unlistenSingle();
      if (btwUnlisten) btwUnlisten();
    };
  }, [dispatch, store]);
}
