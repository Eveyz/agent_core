import type { RunEventPayload } from './types';

/**
 * High-frequency runtime bookkeeping kept outside Immer-managed Redux state.
 *
 * Previously `appliedEventIdsByRun` (up to 4,096 UUID keys per run),
 * `pendingEventsByRun`, and `_thinkBuffers` lived inside the Redux chat slice.
 * Every 60fps streaming dispatch forced Immer to shallow-clone the entire
 * 4,096-key dictionary (~245k key copies/sec) and degraded JSC object shapes
 * on batch `delete` sweeps — even though zero UI components subscribe to them.
 */

const MAX_EVENT_IDS_PER_RUN = 4_096;
const MAX_TRACKED_RUNS = 128;
const MAX_PENDING_REORDER_PER_RUN = 512;

class BoundedEventIdRing {
  private readonly set = new Set<string>();
  private readonly ring: string[] = [];
  private head = 0;

  has(id: string): boolean {
    return this.set.has(id);
  }

  add(id: string): void {
    if (this.set.has(id)) return;
    if (this.ring.length < MAX_EVENT_IDS_PER_RUN) {
      this.ring.push(id);
      this.set.add(id);
      return;
    }
    const evicted = this.ring[this.head];
    if (evicted !== undefined) {
      this.set.delete(evicted);
    }
    this.ring[this.head] = id;
    this.head = (this.head + 1) % MAX_EVENT_IDS_PER_RUN;
    this.set.add(id);
  }

  get size(): number {
    return this.set.size;
  }

  clear(): void {
    this.set.clear();
    this.ring.length = 0;
    this.head = 0;
  }
}

const eventIdsByRun = new Map<string, BoundedEventIdRing>();
const pendingEventsByRun = new Map<string, Map<number, RunEventPayload>>();
const thinkBuffersBySession = new Map<string, Record<string, string>>();

function ensureRunTracked(runId: string): BoundedEventIdRing {
  let ring = eventIdsByRun.get(runId);
  if (ring) return ring;
  ring = new BoundedEventIdRing();
  eventIdsByRun.set(runId, ring);
  if (eventIdsByRun.size > MAX_TRACKED_RUNS) {
    const oldest = eventIdsByRun.keys().next().value;
    if (oldest !== undefined && oldest !== runId) {
      clearRunBookkeeping(oldest);
    }
  }
  return ring;
}

export function hasAppliedEventId(runId: string, eventId: string): boolean {
  return eventIdsByRun.get(runId)?.has(eventId) ?? false;
}

export function markAppliedEventId(runId: string, eventId: string): void {
  ensureRunTracked(runId).add(eventId);
}

export function bufferPendingRunEvent(runId: string, seq: number, event: RunEventPayload): void {
  ensureRunTracked(runId);
  let pending = pendingEventsByRun.get(runId);
  if (!pending) {
    pending = new Map();
    pendingEventsByRun.set(runId, pending);
  }
  pending.set(seq, event);
  if (pending.size > MAX_PENDING_REORDER_PER_RUN) {
    // Drop the highest seq so lower seqs needed to close the gap are preserved.
    let highestSeq = -Infinity;
    for (const k of pending.keys()) {
      if (k > highestSeq) highestSeq = k;
    }
    if (Number.isFinite(highestSeq)) {
      pending.delete(highestSeq);
    }
  }
}

export function takePendingRunEvent(runId: string, seq: number): RunEventPayload | undefined {
  const pending = pendingEventsByRun.get(runId);
  if (!pending) return undefined;
  const ev = pending.get(seq);
  if (ev !== undefined) {
    pending.delete(seq);
    if (pending.size === 0) {
      pendingEventsByRun.delete(runId);
    }
  }
  return ev;
}

export function getThinkBuffersForSession(sessionId: string): Record<string, string> {
  let map = thinkBuffersBySession.get(sessionId);
  if (!map) {
    map = {};
    thinkBuffersBySession.set(sessionId, map);
  }
  return map;
}

export function hasPendingThinkBuffer(sessionId: string, key: string): boolean {
  const map = thinkBuffersBySession.get(sessionId);
  return Boolean(map && map[key] && map[key].length > 0);
}

export function clearSessionThinkBuffers(sessionId: string): void {
  thinkBuffersBySession.delete(sessionId);
}

export function clearRunBookkeeping(runId: string): void {
  eventIdsByRun.get(runId)?.clear();
  eventIdsByRun.delete(runId);
  pendingEventsByRun.delete(runId);
}

export function clearAllBookkeeping(): void {
  for (const ring of eventIdsByRun.values()) ring.clear();
  eventIdsByRun.clear();
  pendingEventsByRun.clear();
  thinkBuffersBySession.clear();
}

export function getBookkeepingStats(): { trackedRuns: number; pendingRuns: number; thinkSessions: number } {
  return {
    trackedRuns: eventIdsByRun.size,
    pendingRuns: pendingEventsByRun.size,
    thinkSessions: thinkBuffersBySession.size,
  };
}
