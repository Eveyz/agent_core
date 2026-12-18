import { useCallback, useSyncExternalStore } from 'react';
import type { StreamLogItem, WorkflowNodeStreamEvent } from './types';

const MAX_ITEMS_PER_NODE = 200;
const MAX_EARLY_BUFFER_EVENTS = 256;
const EMPTY_STREAM: StreamLogItem[] = [];

/**
 * External leaf-level streaming log store (`useSyncExternalStore`) for Workflow Studio.
 *
 * Keeps 30Hz LLM token bursts completely out of Redux/Immer so canvas nodes,
 * React Flow edges, and unrelated app selectors do ZERO work while workflow
 * agents stream. Only the single mounted `<FocusedNodeStream>` subscribed to
 * `nodeKey` re-renders.
 */
class WorkflowStreamStore {
  private readonly streamsByNode = new Map<string, StreamLogItem[]>();
  private readonly listenersByNode = new Map<string, Set<() => void>>();
  private readonly earlyByRun = new Map<string, WorkflowNodeStreamEvent[]>();
  private itemSeq = 0;

  clear(): void {
    this.earlyByRun.clear();
    if (this.streamsByNode.size === 0) return;
    const keys = Array.from(this.streamsByNode.keys());
    this.streamsByNode.clear();
    for (const key of keys) {
      this.notifyNode(key);
    }
  }

  /**
   * Buffer early stream events arriving in the small startup window between
   * `run_studio_workflow` spawning execution and `activeRunId` binding in Redux.
   */
  bufferEarlyEvents(events: WorkflowNodeStreamEvent[]): void {
    for (let i = 0; i < events.length; i++) {
      const ev = events[i];
      let list = this.earlyByRun.get(ev.run_id);
      if (!list) {
        // Keep early map bounded to most recent 4 runs.
        if (this.earlyByRun.size >= 4) {
          const oldest = this.earlyByRun.keys().next().value;
          if (oldest) this.earlyByRun.delete(oldest);
        }
        list = [];
        this.earlyByRun.set(ev.run_id, list);
      }
      if (list.length < MAX_EARLY_BUFFER_EVENTS) {
        list.push(ev);
      }
    }
  }

  drainEarlyEvents(runId: string): WorkflowNodeStreamEvent[] {
    const list = this.earlyByRun.get(runId);
    if (!list || list.length === 0) return [];
    this.earlyByRun.delete(runId);
    return list;
  }

  appendBatch(runId: string | null, events: WorkflowNodeStreamEvent[]): void {
    if (!runId || events.length === 0) return;
    const touchedNodes = new Set<string>();

    for (let i = 0; i < events.length; i++) {
      const ev = events[i];
      if (ev.run_id !== runId) continue;

      const prev = this.streamsByNode.get(ev.node_key);
      const next = prev ? prev.slice() : [];
      const last = next[next.length - 1];

      if (
        last &&
        (ev.kind === 'thinking' || ev.kind === 'text') &&
        last.kind === ev.kind &&
        last.attempt === ev.attempt
      ) {
        next[next.length - 1] = {
          ...last,
          content: last.content + ev.content,
        };
      } else {
        this.itemSeq += 1;
        next.push({
          id: `${ev.node_key}-${ev.attempt}-${this.itemSeq}`,
          attempt: ev.attempt,
          kind: ev.kind,
          content: ev.content,
          tool_name: ev.tool_name || undefined,
          tool_call_id: ev.tool_call_id || undefined,
          is_error: ev.is_error || undefined,
          timestamp: Date.now(),
        });
        if (next.length > MAX_ITEMS_PER_NODE) {
          next.splice(0, next.length - MAX_ITEMS_PER_NODE);
        }
      }

      this.streamsByNode.set(ev.node_key, next);
      touchedNodes.add(ev.node_key);
    }

    for (const key of touchedNodes) {
      this.notifyNode(key);
    }
  }

  getNodeStream(nodeKey: string | null): StreamLogItem[] {
    if (!nodeKey) return EMPTY_STREAM;
    return this.streamsByNode.get(nodeKey) ?? EMPTY_STREAM;
  }

  subscribe(nodeKey: string | null, listener: () => void): () => void {
    if (!nodeKey) return () => {};
    let set = this.listenersByNode.get(nodeKey);
    if (!set) {
      set = new Set();
      this.listenersByNode.set(nodeKey, set);
    }
    set.add(listener);
    return () => {
      const current = this.listenersByNode.get(nodeKey);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) {
        this.listenersByNode.delete(nodeKey);
      }
    };
  }

  private notifyNode(nodeKey: string): void {
    const set = this.listenersByNode.get(nodeKey);
    if (!set) return;
    for (const listener of set) {
      listener();
    }
  }
}

export const workflowStreamStore = new WorkflowStreamStore();

const getServerSnapshot = (): StreamLogItem[] => EMPTY_STREAM;

export function useWorkflowNodeStream(nodeKey: string | null, enabled: boolean): StreamLogItem[] {
  const effectiveKey = enabled ? nodeKey : null;
  const subscribe = useCallback(
    (onStoreChange: () => void) => workflowStreamStore.subscribe(effectiveKey, onStoreChange),
    [effectiveKey],
  );
  const getSnapshot = useCallback(
    () => workflowStreamStore.getNodeStream(effectiveKey),
    [effectiveKey],
  );
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
