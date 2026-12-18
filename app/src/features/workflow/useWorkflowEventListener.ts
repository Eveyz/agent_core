import { useEffect } from 'react';
import { useStore } from 'react-redux';
import { listen } from '@tauri-apps/api/event';
import type { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  workflowStateReceived,
  workflowStreamMetaBatchReceived,
} from './workflowSlice';
import { workflowStreamStore } from './workflowStreamStore';
import type {
  RunSnapshot,
  WorkflowNodeStreamEvent,
} from './types';

function computeActivityLabel(ev: WorkflowNodeStreamEvent): string | undefined {
  if (ev.kind === 'tool_start') return `⚙ ${ev.tool_name}`;
  if (ev.kind === 'thinking') return 'Thinking…';
  if (ev.kind === 'text') return 'Streaming response…';
  if (ev.kind === 'tool_end') return `✓ ${ev.tool_name}`;
  return undefined;
}

/**
 * Subscribe to backend `workflow-state-event` and `workflow-stream-batch`
 * streams while the Workflow Studio is mounted.
 *
 * High-frequency LLM token chunks route directly into `workflowStreamStore`
 * (`useSyncExternalStore`) — bypassing Redux completely unless a batch
 * introduces an approval prompt or changes a node's coarse live-activity label.
 */
export function useWorkflowEventListener(): void {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  useEffect(() => {
    let mounted = true;
    let unlistenState: (() => void) | undefined;
    let unlistenStreamBatch: (() => void) | undefined;
    let streamBuffer: WorkflowNodeStreamEvent[] = [];
    let rafId: number | null = null;

    const flush = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (!mounted || streamBuffer.length === 0) return;
      const batch = streamBuffer;
      streamBuffer = [];

      const workflowState = store.getState().workflow;
      const activeRunId = workflowState.activeRunId;
      if (!activeRunId) {
        // Run was just kicked off and `run_studio_workflow` hasn't returned `run_id` yet:
        // preserve early events (including approval prompts) until `workflowRunBound` drains them.
        if (workflowState.isExecuting) {
          workflowStreamStore.bufferEarlyEvents(batch);
        }
        return;
      }
      if (!workflowState.isExecuting) return;

      // 1. Append full stream items into the external leaf store (0 Redux churn).
      workflowStreamStore.appendBatch(activeRunId, batch);

      // 2. Dispatch to Redux ONLY if an approval arrived or a node's coarse activity label changed.
      const prevActivity = workflowState.nodeLiveActivity;
      let needsRedux = false;
      const nextLabels: Record<string, string> = {};
      for (let i = 0; i < batch.length; i++) {
        const ev = batch[i];
        if (ev.run_id !== activeRunId) continue;
        if (ev.kind === 'approval_required' && ev.prompt_id) {
          needsRedux = true;
        }
        const label = computeActivityLabel(ev);
        if (label) {
          nextLabels[ev.node_key] = label;
        }
      }
      if (!needsRedux) {
        for (const [nodeKey, label] of Object.entries(nextLabels)) {
          if (prevActivity[nodeKey] !== label) {
            needsRedux = true;
            break;
          }
        }
      }
      if (needsRedux) {
        dispatch(workflowStreamMetaBatchReceived(batch));
      }
    };

    const scheduleFlush = (urgent: boolean) => {
      const hidden =
        typeof document !== 'undefined' && document.visibilityState === 'hidden';
      if (urgent || hidden || typeof requestAnimationFrame !== 'function') {
        flush();
        return;
      }
      if (rafId !== null) return;
      rafId = requestAnimationFrame(flush);
    };

    const setup = async () => {
      try {
        const stopState = await listen<{ snapshot: RunSnapshot }>(
          'workflow-state-event',
          (event) => {
            if (!mounted || !event.payload?.snapshot) return;
            // Drain pending stream buffer BEFORE applying terminal/state transitions
            // so late rAF flushes can never re-insert approvals onto a finished run.
            flush();
            dispatch(workflowStateReceived(event.payload));
          },
        );
        if (!mounted) {
          stopState();
        } else {
          unlistenState = stopState;
        }

        const stopStreamBatch = await listen<WorkflowNodeStreamEvent[]>(
          'workflow-stream-batch',
          (event) => {
            if (!mounted || !Array.isArray(event.payload) || event.payload.length === 0) return;
            let hasUrgent = false;
            for (const item of event.payload) {
              streamBuffer.push(item);
              if (item.kind === 'approval_required') hasUrgent = true;
            }
            scheduleFlush(hasUrgent);
          },
        );
        if (!mounted) {
          stopStreamBatch();
        } else {
          unlistenStreamBatch = stopStreamBatch;
        }
      } catch {
        // Ignore in non-Tauri unit test environments (jsdom).
      }
    };

    void setup();

    return () => {
      mounted = false;
      if (rafId !== null) cancelAnimationFrame(rafId);
      unlistenState?.();
      unlistenStreamBatch?.();
    };
  }, [dispatch, store]);
}
