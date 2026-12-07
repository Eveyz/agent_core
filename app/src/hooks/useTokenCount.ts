import { createSelector } from '@reduxjs/toolkit';
import { useState, useEffect } from 'react';
import { useStore } from 'react-redux';
import type { RootState } from '../store';
import { useAppSelector } from './useAppDispatch';
import { roughTokenCount } from '../utils/tokens';
import { selectActiveSessionEntries } from '../features/chat/selectors';

function computeTokenCount(state: RootState): number {
  const entries = selectActiveSessionEntries(state);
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
