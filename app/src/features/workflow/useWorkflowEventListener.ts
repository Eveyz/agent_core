import { useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  workflowStateReceived,
  workflowStreamBatchReceived,
} from './workflowSlice';
import type {
  RunSnapshot,
  WorkflowEvent,
  WorkflowNodeStreamEvent,
} from './types';

/**
 * Subscribe to backend `workflow-state-event` and `workflow-stream-event`
 * streams while the Workflow Studio is mounted. Stream deltas are coalesced
 * per animation frame so high-frequency LLM token chunks never cause render storms.
 */
export function useWorkflowEventListener(): void {
  const dispatch = useAppDispatch();

  useEffect(() => {
    let mounted = true;
    let unlistenState: (() => void) | undefined;
    let unlistenStream: (() => void) | undefined;
    let unlistenStreamBatch: (() => void) | undefined;
    let streamBuffer: WorkflowNodeStreamEvent[] = [];
    let rafId: number | null = null;

    const flush = () => {
      rafId = null;
      if (!mounted || streamBuffer.length === 0) return;
      const batch = streamBuffer;
      streamBuffer = [];
      dispatch(workflowStreamBatchReceived(batch));
    };

    const scheduleFlush = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(flush);
    };

    const setup = async () => {
      try {
        const stopState = await listen<{ snapshot: RunSnapshot; events: WorkflowEvent[] }>(
          'workflow-state-event',
          (event) => {
            if (!mounted || !event.payload?.snapshot) return;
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
            for (const item of event.payload) {
              streamBuffer.push(item);
            }
            scheduleFlush();
          },
        );
        if (!mounted) {
          stopStreamBatch();
        } else {
          unlistenStreamBatch = stopStreamBatch;
        }

        const stopStream = await listen<WorkflowNodeStreamEvent>(
          'workflow-stream-event',
          (event) => {
            if (!mounted || !event.payload) return;
            streamBuffer.push(event.payload);
            scheduleFlush();
          },
        );
        if (!mounted) {
          stopStream();
        } else {
          unlistenStream = stopStream;
        }
      } catch {
        // Ignore in non-Tauri unit test environments (jsdom).
      }
    };

    void setup();

    return () => {
      mounted = false;
      if (rafId !== null) cancelAnimationFrame(rafId);
      if (unlistenState) unlistenState();
      if (unlistenStreamBatch) unlistenStreamBatch();
      if (unlistenStream) unlistenStream();
    };
  }, [dispatch]);
}
