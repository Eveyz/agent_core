import { createSelector } from '@reduxjs/toolkit';
import { useState, useEffect } from 'react';
import { useStore } from 'react-redux';
import type { RootState } from '../store';
import { useAppSelector } from './useAppDispatch';
import { roughTokenCount } from '../utils/tokens';
import { selectActiveSessionEntries } from '../features/chat/selectors';
import { liveStreamStore } from '../features/chat/liveStreamStore';

function computeTokenCount(state: RootState): number {
  const entries = selectActiveSessionEntries(state);
  const sid = state.project.activeSessionId;
  let sum = 0;
  for (const e of entries) {
    if (e.type === 'user' && e.text) {
      sum += roughTokenCount(e.text);
    } else if (e.type === 'turn' && e.blocks) {
      for (const b of e.blocks) {
        if (b.type === 'assistant' || b.type === 'thinking') {
          sum += roughTokenCount(b.text || '');
        } else if (b.type === 'tool') {
          sum += roughTokenCount(b.result || '');
        }
      }
    }
  }
  const pendingChars = liveStreamStore.getPendingCharsForSession(sid);
  if (pendingChars > 0) {
    sum += Math.ceil(pendingChars / 4);
  }
  return sum;
}

/**
 * Truly throttled token count: never subscribes to `entries` at 60fps.
 * Samples `store.getState()` at most once every 500ms while streaming, and
 * recomputes immediately on session switch or when streaming finishes.
 */
export function useTokenCount(): number {
  const store = useStore<RootState>();
  const activeSessionId = useAppSelector((state) => state.project.activeSessionId);
  const isProcessing = useAppSelector((state) => {
    const sid = state.project.activeSessionId;
    return sid ? !!state.chat.processing[sid] : false;
  });
  const entryCount = useAppSelector((state) => {
    const sid = state.project.activeSessionId;
    return sid ? (state.chat.entries[sid]?.length ?? 0) : 0;
  });
  const [displayCount, setDisplayCount] = useState(() => computeTokenCount(store.getState()));

  useEffect(() => {
    setDisplayCount(computeTokenCount(store.getState()));
    if (!isProcessing) return;
    const id = window.setInterval(() => {
      setDisplayCount(computeTokenCount(store.getState()));
    }, 500);
    return () => window.clearInterval(id);
  }, [store, activeSessionId, isProcessing, entryCount]);

  return displayCount;
}

function estimateModelCalls(blocks: any[]): number {
  if (!blocks || blocks.length === 0) return 1;
  let calls = 1;
  let lastWasTool = false;
  for (const b of blocks) {
    if (b.type === 'tool') {
      lastWasTool = true;
    } else if (b.type === 'assistant' || b.type === 'thinking' || b.type === 'error') {
      if (lastWasTool) {
        calls++;
        lastWasTool = false;
      }
    }
  }
  return calls;
}

const selectTurnCount = createSelector(
  [selectActiveSessionEntries],
  (entries) => {
    return entries.reduce((sum, e) => {
      if (e.type === 'turn') {
        if (e.turnIds && e.turnIds.length > 0) {
          return sum + e.turnIds.length;
        }
        return sum + estimateModelCalls(e.blocks || []);
      }
      return sum;
    }, 0);
  }
);

export function useTurnCount(): number {
  return useAppSelector(selectTurnCount);
}

const selectLatestCacheHitRate = createSelector(
  [selectActiveSessionEntries],
  (entries) => {
    for (let i = entries.length - 1; i >= 0; i--) {
      const entry = entries[i];
      if (entry.type === 'turn') {
        return entry.cacheHitRate !== undefined ? entry.cacheHitRate : null;
      }
    }
    return null;
  }
);

export function useCacheHitRate(): number | null {
  return useAppSelector(selectLatestCacheHitRate);
}

export interface TokenSpeedSnapshot {
  tokensPerSec: number | null;
  isLive: boolean;
  outputTokens?: number;
  generationMs?: number;
}

export function formatTokenSpeed(tokensPerSec: number): string {
  if (!Number.isFinite(tokensPerSec) || tokensPerSec <= 0) return '--';
  return tokensPerSec >= 100 ? String(Math.round(tokensPerSec)) : tokensPerSec.toFixed(1);
}

const selectLatestPersistedSpeed = createSelector(
  [selectActiveSessionEntries],
  (entries): string => {
    for (let i = entries.length - 1; i >= 0; i--) {
      const entry = entries[i];
      if (entry.type === 'turn') {
        return `${entry.id}:${entry.tokensPerSec ?? ''}:${entry.outputTokens ?? ''}:${entry.generationMs ?? ''}`;
      }
    }
    return '';
  }
);

function computeTokenSpeedSnapshot(state: RootState, isProcessing: boolean): TokenSpeedSnapshot {
  const entries = selectActiveSessionEntries(state);
  let latestTurn = null;
  for (let i = entries.length - 1; i >= 0; i--) {
    if (entries[i].type === 'turn') {
      latestTurn = entries[i];
      break;
    }
  }
  if (!latestTurn) {
    return { tokensPerSec: null, isLive: false };
  }

  if (isProcessing && latestTurn.streamStartedAt && latestTurn.blocks) {
    // Count tokens emitted in the current model call (all text/thinking blocks
    // after the last tool block, or matching streamMessageId), plus any
    // un-flushed tail buffered in `liveStreamStore`.
    let activeTokens = 0;
    let hasStreamingBlock = false;
    for (let i = latestTurn.blocks.length - 1; i >= 0; i--) {
      const b = latestTurn.blocks[i];
      if (b.type === 'tool') break;
      if (b.type === 'assistant' || b.type === 'thinking') {
        if (b.isStreaming) hasStreamingBlock = true;
        if (
          !latestTurn.streamMessageId ||
          !b.message_id ||
          b.message_id === latestTurn.streamMessageId
        ) {
          activeTokens += roughTokenCount(b.text || '');
        }
      }
    }
    const pendingTexts = liveStreamStore.getPendingTextsForMessage(
      state.project.activeSessionId,
      latestTurn.streamMessageId,
    );
    for (let i = 0; i < pendingTexts.length; i++) {
      activeTokens += roughTokenCount(pendingTexts[i]);
      hasStreamingBlock = true;
    }

    const elapsedMs = Date.now() - latestTurn.streamStartedAt;
    if (hasStreamingBlock && elapsedMs >= 250 && activeTokens >= 2) {
      const liveSpeed = Math.round((activeTokens / (elapsedMs / 1000)) * 10) / 10;
      if (liveSpeed > 0) {
        return { tokensPerSec: liveSpeed, isLive: true };
      }
    }
  }

  if (typeof latestTurn.tokensPerSec === 'number' && latestTurn.tokensPerSec > 0) {
    return {
      tokensPerSec: latestTurn.tokensPerSec,
      isLive: false,
      outputTokens: latestTurn.outputTokens,
      generationMs: latestTurn.generationMs,
    };
  }

  return { tokensPerSec: null, isLive: false };
}

/**
 * Throttled token speed hook (live tok/s while streaming, exact backend tok/s once finished).
 * Polls store at 350ms only during active streaming — zero 60fps Redux churn.
 */
export function useTokenSpeed(): TokenSpeedSnapshot {
  const store = useStore<RootState>();
  const activeSessionId = useAppSelector((state) => state.project.activeSessionId);
  const isProcessing = useAppSelector((state) => {
    const sid = state.project.activeSessionId;
    return sid ? !!state.chat.processing[sid] : false;
  });
  const persistedKey = useAppSelector(selectLatestPersistedSpeed);

  const [snapshot, setSnapshot] = useState<TokenSpeedSnapshot>(() =>
    computeTokenSpeedSnapshot(store.getState(), isProcessing),
  );

  useEffect(() => {
    const update = () => {
      const next = computeTokenSpeedSnapshot(store.getState(), isProcessing);
      setSnapshot((prev) =>
        prev.tokensPerSec === next.tokensPerSec &&
        prev.isLive === next.isLive &&
        prev.outputTokens === next.outputTokens &&
        prev.generationMs === next.generationMs
          ? prev
          : next,
      );
    };
    update();
    if (!isProcessing) return;
    const id = window.setInterval(update, 350);
    return () => window.clearInterval(id);
  }, [store, activeSessionId, isProcessing, persistedKey]);

  return snapshot;
}
