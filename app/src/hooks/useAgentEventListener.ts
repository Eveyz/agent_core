import { useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useAppDispatch } from './useAppDispatch';
import { agentEventsBatch, btwDelta, btwDone, btwError } from '../features/chat/chatSlice';

/**
 * Subscribe to the backend `agent-event` and `btw-event` streams and dispatch
 * updates into the chat slice coalesced to at most one Redux pass per animation frame.
 */
export function useAgentEventListener(): void {
  const dispatch = useAppDispatch();

  useEffect(() => {
    let isMounted = true;
    let unlistenFn: (() => void) | undefined;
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
        dispatch(agentEventsBatch(batch));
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
      const fn = await listen<unknown>('agent-event', (event) => {
        if (!isMounted) return;
        buffer.push(event.payload as string | Record<string, unknown>);
        scheduleFlush();
      });
      if (!isMounted) {
        fn();
      } else {
        unlistenFn = fn;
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
        dispatch(agentEventsBatch(buffer));
        buffer = [];
      }
      if (btwDeltaBuffer.size > 0) {
        for (const item of btwDeltaBuffer.values()) {
          dispatch(btwDelta(item));
        }
        btwDeltaBuffer.clear();
      }
      if (unlistenFn) unlistenFn();
      if (btwUnlisten) btwUnlisten();
    };
  }, [dispatch]);
}
