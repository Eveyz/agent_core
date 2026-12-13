// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { configureStore } from '@reduxjs/toolkit';
import chatReducer, {
  agentEventsBatch,
  runIdSet,
  userMessageSent,
  selectPendingApprovals,
  selectStructureRevision,
} from './chatSlice';
import { clearAllBookkeeping, getBookkeepingStats } from './streamBookkeeping';
import { liveStreamStore, buildLiveStreamKey, computeSmoothRevealStep } from './liveStreamStore';
import { routeAgentEventFrame, flushSessionLiveStreamsToRedux } from '../../hooks/useAgentEventListener';
import type { RootState } from '../../store';

function createTestStore() {
  return configureStore({
    reducer: {
      chat: chatReducer,
      project: (state = { activeSessionId: 's1' as string | null }) => state,
    },
    middleware: (getDefault) =>
      getDefault({ immutableCheck: false, serializableCheck: false }),
  });
}

describe('streaming performance & isolation pipeline', () => {
  beforeEach(() => {
    clearAllBookkeeping();
    liveStreamStore.clearAll();
  });

  it('routes 500 continuation deltas into liveStreamStore with ZERO Redux dispatches and flushes atomically', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'explain rust', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-1', sessionId: 's1' }));

    // Bootstrap turn + first chunk via Redux so block & streamStartedAt exist.
    routeAgentEventFrame(
      [
        { event: 'turn_started', run_id: 'run-1', event_id: 'ev-1', seq: 1, turn_id: 't1', index: 0 },
        { event: 'model_streaming', run_id: 'run-1', event_id: 'ev-2', seq: 2, turn_id: 't1', message_id: 'msg-1', delta: { Text: 'Hello' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    const dispatchSpy = vi.spyOn(store, 'dispatch');
    const entriesRefBefore = store.getState().chat.entries.s1;
    const revBefore = selectStructureRevision(store.getState() as unknown as RootState);

    const key = buildLiveStreamKey('s1', undefined, 'msg-1', 'assistant')!;
    let leafNotifications = 0;
    const unsub = liveStreamStore.subscribe(key, () => {
      leafNotifications += 1;
    });

    // Stream 500 continuation frames.
    for (let i = 0; i < 500; i++) {
      routeAgentEventFrame(
        [
          {
            event: 'model_streaming',
            run_id: 'run-1',
            event_id: `ev-cont-${i}`,
            seq: 3 + i,
            turn_id: 't1',
            message_id: 'msg-1',
            delta: { Text: ` word${i}` },
          },
        ],
        () => store.getState() as unknown as RootState,
        store.dispatch as unknown as import('../../store').AppDispatch,
      );
    }

    // ZERO Redux dispatches, ZERO entries ref churn, ZERO structureRevision bumps!
    expect(dispatchSpy).not.toHaveBeenCalled();
    expect(store.getState().chat.entries.s1).toBe(entriesRefBefore);
    expect(selectStructureRevision(store.getState() as unknown as RootState)).toBe(revBefore);
    expect(leafNotifications).toBe(500);
    expect(liveStreamStore.getText(key)).toContain('word499');
    expect(liveStreamStore.getLastSeq('run-1')).toBe(502);

    // Structural boundary (`message_end`) flushes all 500 chunks atomically in 1 dispatch!
    routeAgentEventFrame(
      [
        {
          event: 'message_end',
          run_id: 'run-1',
          event_id: 'ev-end',
          seq: 503,
          turn_id: 't1',
          message_id: 'msg-1',
        },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    unsub();
    expect(dispatchSpy).toHaveBeenCalledTimes(1);
    expect(liveStreamStore.getText(key)).toBe('');
    expect(store.getState().chat.lastSeqByRun['run-1']).toBe(503);
    expect(store.getState().chat.pendingGapByRun['run-1']).toBeUndefined();

    const turn = store.getState().chat.entries.s1.find((e) => e.type === 'turn');
    const assistant = turn?.blocks?.find((b) => b.type === 'assistant');
    expect(assistant && assistant.type === 'assistant' && assistant.isStreaming).toBe(false);
    expect(assistant && assistant.type === 'assistant' && assistant.text.startsWith('Hello word0')).toBe(true);
    expect(assistant && assistant.type === 'assistant' && assistant.text.endsWith(' word499')).toBe(true);
  });

  it('handles interleaved main + subagent continuation streams without seq gaps', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'parallel', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-2', sessionId: 's1' }));

    routeAgentEventFrame(
      [
        { event: 'turn_started', run_id: 'run-2', event_id: 's-1', seq: 1, turn_id: 't1', index: 0 },
        { event: 'subagent_started', run_id: 'run-2', event_id: 's-2', seq: 2, turn_id: 't1', subagent_id: 'sa-1', role_name: 'worker', task: 'work' },
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-3', seq: 3, turn_id: 't1', message_id: 'm-main', delta: { Text: 'M0' } },
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-4', seq: 4, turn_id: 't1', subagent_id: 'sa-1', message_id: 'm-sa', delta: { Text: 'S0' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    const dispatchSpy = vi.spyOn(store, 'dispatch');

    // Interleave main and subagent seqs 5, 6, 7, 8 directly through liveStreamStore.
    routeAgentEventFrame(
      [
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-5', seq: 5, turn_id: 't1', message_id: 'm-main', delta: { Text: 'M1' } },
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-6', seq: 6, turn_id: 't1', subagent_id: 'sa-1', message_id: 'm-sa', delta: { Text: 'S1' } },
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-7', seq: 7, turn_id: 't1', message_id: 'm-main', delta: { Text: 'M2' } },
        { event: 'model_streaming', run_id: 'run-2', event_id: 's-8', seq: 8, turn_id: 't1', subagent_id: 'sa-1', message_id: 'm-sa', delta: { Text: 'S2' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );
    expect(dispatchSpy).not.toHaveBeenCalled();

    // Flush via run_completed (seq 9) — both streams commit cleanly and bookkeeping clears!
    routeAgentEventFrame(
      [
        { event: 'run_completed', run_id: 'run-2', event_id: 's-9', seq: 9, turn_id: 't1' },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    expect(store.getState().chat.pendingGapByRun['run-2']).toBeUndefined();
    expect(store.getState().chat.lastSeqByRun['run-2']).toBe(9);
    const mainTurn = store.getState().chat.entries.s1.find((e) => e.type === 'turn');
    const mainAssistant = mainTurn?.blocks?.find((b) => b.type === 'assistant');
    const saAssistant = store.getState().chat.subagents.s1['sa-1']?.blocks.find((b) => b.type === 'assistant');
    expect(mainAssistant && mainAssistant.type === 'assistant' && mainAssistant.text).toBe('M0M1M2');
    expect(saAssistant && saAssistant.type === 'assistant' && saAssistant.text).toBe('S0S1S2');
    expect(getBookkeepingStats().trackedRuns).toBe(0);
  });

  it('routes inline <think> tag boundaries back through Redux and flushes prior text', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'think', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-3', sessionId: 's1' }));

    routeAgentEventFrame(
      [
        { event: 'turn_started', run_id: 'run-3', seq: 1, turn_id: 't1', index: 0 },
        { event: 'model_streaming', run_id: 'run-3', seq: 2, turn_id: 't1', message_id: 'm1', delta: { Text: 'Start ' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    routeAgentEventFrame(
      [
        { event: 'model_streaming', run_id: 'run-3', seq: 3, turn_id: 't1', message_id: 'm1', delta: { Text: 'middle ' } },
        { event: 'model_streaming', run_id: 'run-3', seq: 4, turn_id: 't1', message_id: 'm1', delta: { Text: '<think>secret</think>done' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    const turn = store.getState().chat.entries.s1.find((e) => e.type === 'turn');
    const thinking = turn?.blocks?.find((b) => b.type === 'thinking');
    const assistant = turn?.blocks?.find((b) => b.type === 'assistant');
    expect(thinking && thinking.type === 'thinking' && thinking.text).toBe('secret');
    expect(assistant && assistant.type === 'assistant' && assistant.text).toBe('Start middle done');
  });

  it('preserves buffered text when flushed before abort', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'abort me', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-4', sessionId: 's1' }));

    routeAgentEventFrame(
      [
        { event: 'turn_started', run_id: 'run-4', seq: 1, turn_id: 't1', index: 0 },
        { event: 'model_streaming', run_id: 'run-4', seq: 2, turn_id: 't1', message_id: 'm1', delta: { Text: 'Part1' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );
    routeAgentEventFrame(
      [
        { event: 'model_streaming', run_id: 'run-4', seq: 3, turn_id: 't1', message_id: 'm1', delta: { Text: '+Part2' } },
      ],
      () => store.getState() as unknown as RootState,
      store.dispatch as unknown as import('../../store').AppDispatch,
    );

    flushSessionLiveStreamsToRedux(
      store.dispatch as unknown as import('../../store').AppDispatch,
      's1',
    );
    const turn = store.getState().chat.entries.s1.find((e) => e.type === 'turn');
    const assistant = turn?.blocks?.find((b) => b.type === 'assistant');
    expect(assistant && assistant.type === 'assistant' && assistant.text).toBe('Part1+Part2');
  });

  it('keeps selectPendingApprovals referentially stable while text streams', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'approve', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-5', sessionId: 's1' }));
    store.dispatch(
      agentEventsBatch([
        { event: 'turn_started', run_id: 'run-5', turn_id: 't1', index: 0 },
        {
          event: 'approval_required',
          run_id: 'run-5',
          turn_id: 't1',
          prompt_id: 'ap-1',
          tool_name: 'shell',
          tool_input: { command: 'ls' },
          danger_level: 'high',
          explanation: 'list files',
        },
      ]),
    );

    const first = selectPendingApprovals(store.getState() as unknown as RootState);
    expect(first).toHaveLength(1);

    // Even when a Redux text update creates a new entries array, selector preserves reference!
    store.dispatch(
      agentEventsBatch([
        { event: 'model_streaming', run_id: 'run-5', turn_id: 't1', message_id: 'm1', delta: { Text: 'streaming chunk' } },
      ]),
    );
    const second = selectPendingApprovals(store.getState() as unknown as RootState);
    expect(second).toBe(first);
  });

  it('processes 50 KB of direct Redux streaming deltas without O(N²) regex or Immer 4096-key blowup', () => {
    const store = createTestStore();
    store.dispatch(userMessageSent({ text: 'long essay', model: 'm1', sessionId: 's1' }));
    store.dispatch(runIdSet({ runId: 'run-perf', sessionId: 's1' }));
    store.dispatch(
      agentEventsBatch([
        { event: 'turn_started', run_id: 'run-perf', event_id: 'p-0', seq: 0, turn_id: 't1', index: 0 },
        { event: 'message_start', run_id: 'run-perf', event_id: 'p-1', seq: 1, turn_id: 't1', message_id: 'm1' },
      ]),
    );

    const chunk = 'Streaming realistic markdown text with `code` and prose.\n'.repeat(1);
    const started = performance.now();
    // 900 chunks (~51 KB total) directly through Redux reducer (worst-case stress test).
    for (let i = 0; i < 900; i++) {
      store.dispatch(
        agentEventsBatch([
          {
            event: 'model_streaming',
            run_id: 'run-perf',
            event_id: `p-ev-${i + 2}`,
            seq: i + 2,
            turn_id: 't1',
            message_id: 'm1',
            delta: { Text: chunk },
          },
        ]),
      );
    }
    const elapsedMs = performance.now() - started;

    // Redux `appliedEventIdsByRun` stays completely empty (zero Immer 4096-key cloning!).
    expect(Object.keys(store.getState().chat.appliedEventIdsByRun)).toHaveLength(0);
    expect(elapsedMs).toBeLessThan(250);
  });

  it('smooths bursty chunks across rAF frames without splitting emojis or losing text on flush', () => {
    const frames: FrameRequestCallback[] = [];
    const origRaf = globalThis.requestAnimationFrame;
    const origCancel = globalThis.cancelAnimationFrame;
    let idSeq = 1;
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      frames.push(cb);
      return idSeq++;
    });
    vi.stubGlobal('cancelAnimationFrame', vi.fn());

    try {
      liveStreamStore.setSmoothingEnabled(true);
      const burst = 'Hello 🚀🔥 smooth streaming response with emojis and Chinese 台湾本地厂商 test!';
      const key = liveStreamStore.append({
        runId: 'run-smooth',
        sessionId: 's1',
        messageId: 'm-smooth',
        kind: 'assistant',
        chunk: burst,
        seq: 2,
      });

      // First slice reveals immediately (0ms onset lag), remainder is paced across rAFs.
      const firstReveal = liveStreamStore.getText(key);
      expect(firstReveal.length).toBeGreaterThan(0);
      expect(firstReveal.length).toBeLessThan(burst.length);
      // Must never cut an emoji UTF-16 surrogate pair in half.
      expect(firstReveal).not.toMatch(/[\uD800-\uDBFF]$/);
      expect(frames.length).toBe(1);

      // Step one animation frame -> reveals more while staying monotonic and lossless.
      const cb = frames.shift()!;
      cb(16.67);
      const secondReveal = liveStreamStore.getText(key);
      expect(secondReveal.length).toBeGreaterThan(firstReveal.length);
      expect(secondReveal).not.toMatch(/[\uD800-\uDBFF]$/);

      // Mid-smooth structural flush MUST deliver 100% of the received text (zero chars lost!).
      const flushed = liveStreamStore.consumeRunSilent('run-smooth');
      expect(flushed).toHaveLength(1);
      expect(flushed[0].delta.Text).toBe(burst);
      expect(liveStreamStore.getText(key)).toBe('');
      expect(computeSmoothRevealStep(100, 16.67)).toBeGreaterThan(20);
      expect(computeSmoothRevealStep(100, 16.67)).toBeLessThan(60);
    } finally {
      liveStreamStore.setSmoothingEnabled(false);
      vi.stubGlobal('requestAnimationFrame', origRaf);
      vi.stubGlobal('cancelAnimationFrame', origCancel);
    }
  });
});
