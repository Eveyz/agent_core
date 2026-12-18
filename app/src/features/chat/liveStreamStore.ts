import { useCallback, useSyncExternalStore } from 'react';
import type { DeltaPayload } from './types';

export type LiveStreamKind = 'assistant' | 'thinking';

export interface LiveStreamEntry {
  key: string;
  runId: string;
  sessionId: string;
  turnId?: string;
  subagentId?: string;
  messageId: string;
  kind: LiveStreamKind;
  /** Full lossless received text (always used on Redux flush / abort / token metrics). */
  text: string;
  /** Number of UTF-16 code units currently revealed to the UI. */
  displayedLen: number;
  /** Cached revealed slice (`text.slice(0, displayedLen)`) for referentially stable snapshots. */
  displayedText: string;
  firstSeq?: number;
  lastSeq?: number;
}

export interface CoalescedStreamEvent {
  event: 'model_streaming';
  run_id: string;
  session_id: string;
  turn_id?: string;
  subagent_id?: string;
  message_id: string;
  delta: DeltaPayload;
  seq?: number;
  _isCoalescedFlush: true;
}

/**
 * Builds a stable key identifying one streaming text or thinking block.
 */
export function buildLiveStreamKey(
  sessionId: string | null | undefined,
  subagentId: string | undefined,
  messageId: string | undefined,
  kind: LiveStreamKind,
): string | null {
  if (!sessionId || !messageId) return null;
  return `${sessionId}\0${subagentId ?? ''}\0${messageId}\0${kind}`;
}

/**
 * Performance-first adaptive stream pacer constants.
 *
 * Smooths bursty upstream SSE packets (e.g. 80ms silence -> 90-char jump) into
 * steady 60/120Hz frame-paced flow without adding extra DOM nodes, Redux churn,
 * or trailing end-of-stream delay.
 */
const NOMINAL_FRAME_MS = 16.67;
/** If a single frame's leaf render takes longer than this, temporarily back off to 30fps. */
const HEAVY_FRAME_THROTTLE_MS = 6;
/** If a single frame exceeds this budget, snap directly so 60fps is never sacrificed. */
const HEAVY_FRAME_SNAP_MS = 12;
const BACKOFF_MIN_INTERVAL_MS = 32;

/**
 * Never slice right between a UTF-16 high/low surrogate pair (prevents flashing `` on emojis).
 */
function snapToCodePointBoundary(text: string, targetLen: number): number {
  if (targetLen <= 0) return 0;
  if (targetLen >= text.length) return text.length;
  const code = text.charCodeAt(targetLen - 1);
  // High surrogate (0xD800..0xDBFF) — include its paired low surrogate.
  if (code >= 0xd800 && code <= 0xdbff && targetLen < text.length) {
    return targetLen + 1;
  }
  return targetLen;
}

/**
 * Computes how many UTF-16 chars to reveal this frame given the unread backlog
 * and elapsed frame delta `dtMs`.
 *
 * Uses critically-damped proportional catch-up:
 * - Small bursts (1-24 chars) glide out over ~3-5 frames (~60-80ms).
 * - Medium bursts (25-200 chars) drain smoothly (~100-140ms half-life) so proxy
 *   jitter turns into liquid continuous flow.
 * - Large bursts (>300 chars) accelerate aggressively so fast models (200-500 tok/s)
 *   never lag noticeably behind.
 */
export function computeSmoothRevealStep(backlog: number, dtMs: number): number {
  if (backlog <= 0) return 0;
  const frameScale = Math.max(0.25, Math.min(3, dtMs / NOMINAL_FRAME_MS));
  let ratio: number;
  if (backlog <= 12) {
    ratio = 0.42;
  } else if (backlog <= 64) {
    ratio = 0.30;
  } else if (backlog <= 240) {
    ratio = 0.34;
  } else {
    ratio = 0.48;
  }
  const step = Math.max(1, Math.ceil(backlog * ratio * frameScale));
  return Math.min(backlog, step);
}

function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

function isDocumentHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

function nowMs(): number {
  return typeof performance !== 'undefined' && typeof performance.now === 'function'
    ? performance.now()
    : Date.now();
}

/**
 * External leaf-level streaming text store (`useSyncExternalStore`) with an
 * adaptive, frame-budget-guarded rAF smoother.
 *
 * Continuation text/thinking deltas append here in O(1) and notify ONLY the
 * single mounted leaf component subscribed to that block's key — completely
 * bypassing Redux dispatches, Immer draft cloning, and parent/sidebar re-renders.
 *
 * Whenever a structural boundary occurs (tool call, message_end, turn_ended,
 * abort, resync, etc.), the caller atomically consumes the FULL received text via
 * `consume*Silent()` and prepends ONE coalesced event into the Redux batch.
 */
class LiveStreamStore {
  private readonly entries = new Map<string, LiveStreamEntry>();
  private readonly listenersByKey = new Map<string, Set<() => void>>();
  private readonly lastActivityBySession = new Map<string, number>();
  private readonly lastSeqByRun = new Map<string, number>();
  private readonly activeSmoothKeys = new Set<string>();

  private smoothingEnabled = !import.meta.env.VITEST;
  private rafId: number | null = null;
  private lastTickMs = 0;
  private backoffUntilMs = 0;

  /** Toggle rAF smoothing (enabled in browser runtime; opt-in during Vitest). */
  setSmoothingEnabled(enabled: boolean): void {
    this.smoothingEnabled = enabled;
    if (!enabled) {
      this.snapAllPending();
    }
  }

  private shouldSmooth(): boolean {
    return (
      this.smoothingEnabled &&
      typeof requestAnimationFrame === 'function' &&
      !isDocumentHidden() &&
      !prefersReducedMotion()
    );
  }

  append(params: {
    runId: string;
    sessionId: string;
    turnId?: string;
    subagentId?: string;
    messageId: string;
    kind: LiveStreamKind;
    chunk: string;
    seq?: number;
  }): string {
    const key = `${params.sessionId}\0${params.subagentId ?? ''}\0${params.messageId}\0${params.kind}`;
    const smooth = this.shouldSmooth();
    let entry = this.entries.get(key);

    if (entry) {
      entry.text += params.chunk;
      if (params.turnId) entry.turnId = params.turnId;
      if (typeof params.seq === 'number') {
        if (entry.firstSeq === undefined) entry.firstSeq = params.seq;
        entry.lastSeq = params.seq;
      }
    } else {
      entry = {
        key,
        runId: params.runId,
        sessionId: params.sessionId,
        turnId: params.turnId,
        subagentId: params.subagentId,
        messageId: params.messageId,
        kind: params.kind,
        text: params.chunk,
        displayedLen: 0,
        displayedText: '',
        firstSeq: params.seq,
        lastSeq: params.seq,
      };
      this.entries.set(key, entry);
    }

    if (typeof params.seq === 'number') {
      const prev = this.lastSeqByRun.get(params.runId);
      if (prev === undefined || params.seq > prev) {
        this.lastSeqByRun.set(params.runId, params.seq);
      }
    }
    this.lastActivityBySession.set(params.sessionId, Date.now());

    if (!smooth || entry.text.length - entry.displayedLen <= 2) {
      // Immediate reveal when smoothing is disabled, hidden, reduced-motion, or tiny 1-2 char trickle.
      entry.displayedLen = entry.text.length;
      entry.displayedText = entry.text;
      this.activeSmoothKeys.delete(key);
      this.notifyKey(key);
    } else {
      const wasIdle = !this.activeSmoothKeys.has(key);
      this.activeSmoothKeys.add(key);
      if (wasIdle) {
        // Reveal the first slice immediately (0ms added onset latency), then
        // pace the remainder smoothly across upcoming animation frames.
        const backlog = entry.text.length - entry.displayedLen;
        const step = computeSmoothRevealStep(backlog, NOMINAL_FRAME_MS);
        const nextLen = snapToCodePointBoundary(entry.text, entry.displayedLen + step);
        entry.displayedLen = nextLen;
        entry.displayedText = nextLen >= entry.text.length ? entry.text : entry.text.slice(0, nextLen);
        if (nextLen >= entry.text.length) {
          this.activeSmoothKeys.delete(key);
        }
        this.notifyKey(key);
      }
      if (this.activeSmoothKeys.has(key)) {
        this.scheduleSmoothTick();
      }
    }
    return key;
  }

  private scheduleSmoothTick(): void {
    if (this.rafId !== null || this.activeSmoothKeys.size === 0) return;
    this.lastTickMs = nowMs();
    this.rafId = requestAnimationFrame(this.onSmoothTick);
  }

  private readonly onSmoothTick = (): void => {
    this.rafId = null;
    if (this.activeSmoothKeys.size === 0) return;

    const tickStart = nowMs();

    // If tab went hidden or user toggled reduced motion mid-stream, snap instantly & stop rAF.
    if (!this.shouldSmooth()) {
      this.snapAllPending();
      return;
    }

    // Performance circuit-breaker backoff (30fps temporarily after a heavy >6ms render frame).
    if (tickStart < this.backoffUntilMs) {
      this.rafId = requestAnimationFrame(this.onSmoothTick);
      return;
    }

    const dtMs = Math.max(4, Math.min(50, tickStart - this.lastTickMs));
    this.lastTickMs = tickStart;

    const keysToProcess = Array.from(this.activeSmoothKeys);
    let maxNotifyCostMs = 0;

    for (let i = 0; i < keysToProcess.length; i++) {
      const key = keysToProcess[i];
      const entry = this.entries.get(key);
      if (!entry || entry.displayedLen >= entry.text.length) {
        this.activeSmoothKeys.delete(key);
        continue;
      }

      const backlog = entry.text.length - entry.displayedLen;
      const step = computeSmoothRevealStep(backlog, dtMs);
      const nextLen = snapToCodePointBoundary(entry.text, entry.displayedLen + step);

      entry.displayedLen = nextLen;
      entry.displayedText = nextLen >= entry.text.length ? entry.text : entry.text.slice(0, nextLen);
      if (nextLen >= entry.text.length) {
        this.activeSmoothKeys.delete(key);
      }

      const t0 = nowMs();
      this.notifyKey(key);
      const cost = nowMs() - t0;
      if (cost > maxNotifyCostMs) maxNotifyCostMs = cost;

      // Hard frame-budget guard: if notifying this block exceeded 12ms, snap it
      // directly so we never compound frame drops on complex tables/math.
      if (cost >= HEAVY_FRAME_SNAP_MS && entry.displayedLen < entry.text.length) {
        entry.displayedLen = entry.text.length;
        entry.displayedText = entry.text;
        this.activeSmoothKeys.delete(key);
        this.notifyKey(key);
      }
    }

    if (maxNotifyCostMs >= HEAVY_FRAME_THROTTLE_MS) {
      this.backoffUntilMs = nowMs() + BACKOFF_MIN_INTERVAL_MS;
    }

    if (this.activeSmoothKeys.size > 0) {
      this.rafId = requestAnimationFrame(this.onSmoothTick);
    }
  };

  private snapAllPending(): void {
    if (this.rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    if (this.activeSmoothKeys.size === 0) return;
    const keys = Array.from(this.activeSmoothKeys);
    this.activeSmoothKeys.clear();
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      const entry = this.entries.get(key);
      if (!entry || entry.displayedLen >= entry.text.length) continue;
      entry.displayedLen = entry.text.length;
      entry.displayedText = entry.text;
      this.notifyKey(key);
    }
  }

  private cancelRafIfIdle(): void {
    if (this.activeSmoothKeys.size === 0 && this.rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }

  touchActivity(sessionId: string): void {
    this.lastActivityBySession.set(sessionId, Date.now());
  }

  getLastActivityAt(sessionId: string | null | undefined): number | undefined {
    if (!sessionId) return undefined;
    return this.lastActivityBySession.get(sessionId);
  }

  getLastSeq(runId: string | null | undefined): number | undefined {
    if (!runId) return undefined;
    return this.lastSeqByRun.get(runId);
  }

  clearRunTracking(runId: string): void {
    this.lastSeqByRun.delete(runId);
  }

  /** Returns the currently revealed text slice for UI rendering. */
  getText(key: string | null): string {
    if (!key) return '';
    return this.entries.get(key)?.displayedText ?? '';
  }

  /** Returns the full received text (including any unrevealed smoothing backlog). */
  getReceivedText(key: string | null): string {
    if (!key) return '';
    return this.entries.get(key)?.text ?? '';
  }

  hasPendingForRun(runId: string): boolean {
    for (const entry of this.entries.values()) {
      if (entry.runId === runId) return true;
    }
    return false;
  }

  hasPendingForSession(sessionId: string): boolean {
    for (const entry of this.entries.values()) {
      if (entry.sessionId === sessionId) return true;
    }
    return false;
  }

  /**
   * Returns total buffered characters for a session (for throttled token count).
   */
  getPendingCharsForSession(sessionId: string | null | undefined): number {
    if (!sessionId) return 0;
    let total = 0;
    for (const entry of this.entries.values()) {
      if (entry.sessionId === sessionId && !entry.subagentId) {
        total += entry.text.length;
      }
    }
    return total;
  }

  /**
   * Returns buffered text fragments for a specific message (for throttled tok/s).
   */
  getPendingTextsForMessage(
    sessionId: string | null | undefined,
    messageId: string | undefined,
  ): string[] {
    if (!sessionId) return [];
    const texts: string[] = [];
    for (const entry of this.entries.values()) {
      if (entry.sessionId !== sessionId || entry.subagentId) continue;
      if (messageId && entry.messageId !== messageId) continue;
      if (entry.text) texts.push(entry.text);
    }
    return texts;
  }

  /**
   * Silently removes all buffered entries for `runId` and returns coalesced
   * synthetic `model_streaming` payloads with the FULL lossless `entry.text`
   * ordered by `firstSeq` so the caller can prepend them into the SAME
   * synchronous Redux `agentEventsBatch` dispatch.
   */
  consumeRunSilent(runId: string): CoalescedStreamEvent[] {
    const matched: LiveStreamEntry[] = [];
    for (const [key, entry] of this.entries.entries()) {
      if (entry.runId === runId) {
        matched.push(entry);
        this.entries.delete(key);
        this.activeSmoothKeys.delete(key);
      }
    }
    this.cancelRafIfIdle();
    if (matched.length === 0) return [];
    matched.sort((a, b) => (a.firstSeq ?? 0) - (b.firstSeq ?? 0));
    return matched.map(entryToCoalescedEvent);
  }

  consumeSessionSilent(sessionId: string): CoalescedStreamEvent[] {
    const matched: LiveStreamEntry[] = [];
    for (const [key, entry] of this.entries.entries()) {
      if (entry.sessionId === sessionId) {
        matched.push(entry);
        this.entries.delete(key);
        this.activeSmoothKeys.delete(key);
      }
    }
    this.cancelRafIfIdle();
    if (matched.length === 0) return [];
    matched.sort((a, b) => (a.firstSeq ?? 0) - (b.firstSeq ?? 0));
    return matched.map(entryToCoalescedEvent);
  }

  /** Drop buffered entries for a purged/cleared session and notify mounted leaves. */
  clearSession(sessionId: string): void {
    const clearedKeys: string[] = [];
    for (const [key, entry] of this.entries.entries()) {
      if (entry.sessionId === sessionId) {
        this.entries.delete(key);
        this.activeSmoothKeys.delete(key);
        clearedKeys.push(key);
      }
    }
    this.cancelRafIfIdle();
    this.lastActivityBySession.delete(sessionId);
    for (const key of clearedKeys) {
      this.notifyKey(key);
    }
  }

  clearAll(): void {
    const keys = Array.from(this.entries.keys());
    this.entries.clear();
    this.activeSmoothKeys.clear();
    this.cancelRafIfIdle();
    this.lastActivityBySession.clear();
    this.lastSeqByRun.clear();
    this.backoffUntilMs = 0;
    for (const key of keys) {
      this.notifyKey(key);
    }
  }

  subscribe(key: string | null, listener: () => void): () => void {
    if (!key) return () => {};
    let set = this.listenersByKey.get(key);
    if (!set) {
      set = new Set();
      this.listenersByKey.set(key, set);
    }
    set.add(listener);
    return () => {
      const current = this.listenersByKey.get(key);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) {
        this.listenersByKey.delete(key);
      }
    };
  }

  private notifyKey(key: string): void {
    const set = this.listenersByKey.get(key);
    if (!set) return;
    for (const listener of set) {
      listener();
    }
  }
}

function entryToCoalescedEvent(entry: LiveStreamEntry): CoalescedStreamEvent {
  const delta: DeltaPayload =
    entry.kind === 'thinking'
      ? { Thinking: entry.text }
      : { Text: entry.text };
  return {
    event: 'model_streaming',
    run_id: entry.runId,
    session_id: entry.sessionId,
    turn_id: entry.turnId,
    subagent_id: entry.subagentId,
    message_id: entry.messageId,
    delta,
    ...(typeof entry.lastSeq === 'number' ? { seq: entry.lastSeq } : {}),
    _isCoalescedFlush: true,
  };
}

export const liveStreamStore = new LiveStreamStore();

/**
 * Subscribe a single leaf component to live un-committed text appended to its
 * streaming block without subscribing to Redux `entries`.
 */
const getServerEmptySnapshot = () => '';

export function useLiveStreamText(key: string | null): string {
  const subscribe = useCallback(
    (onStoreChange: () => void) => liveStreamStore.subscribe(key, onStoreChange),
    [key],
  );
  const getSnapshot = useCallback(() => liveStreamStore.getText(key), [key]);
  return useSyncExternalStore(subscribe, getSnapshot, getServerEmptySnapshot);
}
