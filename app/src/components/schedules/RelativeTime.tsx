import { memo, useEffect, useState } from 'react';
import { formatRelativeFuture, formatRelativePast } from './scheduleUtils';

type TickListener = (nowMs: number) => void;

const fastListeners = new Set<TickListener>();
const slowListeners = new Set<TickListener>();
let fastTimer: ReturnType<typeof setInterval> | null = null;
let slowTimer: ReturnType<typeof setInterval> | null = null;
let visibilityBound = false;

function broadcast(set: Set<TickListener>): void {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
  const now = Date.now();
  for (const listener of set) {
    listener(now);
  }
}

function handleVisibilityChange(): void {
  if (typeof document === 'undefined' || document.visibilityState !== 'visible') return;
  const now = Date.now();
  for (const listener of fastListeners) listener(now);
  for (const listener of slowListeners) listener(now);
}

function syncVisibilityListener(): void {
  if (typeof document === 'undefined') return;
  const needed = fastListeners.size > 0 || slowListeners.size > 0;
  if (needed && !visibilityBound) {
    document.addEventListener('visibilitychange', handleVisibilityChange);
    visibilityBound = true;
  } else if (!needed && visibilityBound) {
    document.removeEventListener('visibilitychange', handleVisibilityChange);
    visibilityBound = false;
  }
}

function subscribeClock(fast: boolean, listener: TickListener): () => void {
  const target = fast ? fastListeners : slowListeners;
  target.add(listener);
  if (fast && fastTimer === null) {
    fastTimer = setInterval(() => broadcast(fastListeners), 1000);
  } else if (!fast && slowTimer === null) {
    slowTimer = setInterval(() => broadcast(slowListeners), 30_000);
  }
  syncVisibilityListener();

  return () => {
    target.delete(listener);
    if (fast && fastListeners.size === 0 && fastTimer !== null) {
      clearInterval(fastTimer);
      fastTimer = null;
    } else if (!fast && slowListeners.size === 0 && slowTimer !== null) {
      clearInterval(slowTimer);
      slowTimer = null;
    }
    syncVisibilityListener();
  };
}

function needsSecondPrecision(iso: string | null | undefined, direction: 'future' | 'past', nowMs: number): boolean {
  if (!iso) return false;
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return false;
  if (direction === 'future') {
    const diffMs = ts - nowMs;
    // formatRelativeFuture shows seconds only when 0 < diff < 10 minutes.
    return diffMs > 0 && diffMs < 600_000;
  }
  // formatRelativePast shows seconds only when 0 <= diff < 60 seconds.
  const diffMs = nowMs - ts;
  return diffMs >= 0 && diffMs < 60_000;
}

export const RelativeTime = memo(function RelativeTime({
  iso,
  direction,
  prefix = '',
}: {
  iso: string | null | undefined;
  direction: 'future' | 'past';
  prefix?: string;
}) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const fast = needsSecondPrecision(iso, direction, nowMs);

  useEffect(() => {
    if (!iso) return;
    return subscribeClock(fast, setNowMs);
  }, [iso, fast]);

  const formatted =
    direction === 'future'
      ? formatRelativeFuture(iso, nowMs)
      : formatRelativePast(iso, nowMs);

  return <>{prefix}{formatted}</>;
});
