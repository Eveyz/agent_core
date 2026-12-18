import { useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useAppDispatch } from './useAppDispatch';
import { previewEventsBatch } from '../features/preview/previewSlice';
import type { PreviewEvent } from '../features/preview/previewApi';

export function usePreviewEvents(): void {
  const dispatch = useAppDispatch();

  useEffect(() => {
    let isMounted = true;
    let unlisten: (() => void) | undefined;
    let buffer: PreviewEvent[] = [];
    let rafId: number | null = null;

    const flush = () => {
      rafId = null;
      if (!isMounted || buffer.length === 0) return;
      const batch = buffer;
      buffer = [];
      dispatch(previewEventsBatch(batch));
    };

    const scheduleFlush = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(flush);
    };

    const setup = async () => {
      const fn = await listen<PreviewEvent>('preview-event', (event) => {
        if (!isMounted || !event.payload) return;
        buffer.push(event.payload);
        // Lifecycle/status/error events flush immediately; high-volume dev-server logs coalesce per frame.
        if (event.payload.type === 'log') {
          scheduleFlush();
        } else {
          if (rafId !== null) {
            cancelAnimationFrame(rafId);
            rafId = null;
          }
          flush();
        }
      });
      if (!isMounted) {
        fn();
      } else {
        unlisten = fn;
      }
    };

    void setup();

    return () => {
      isMounted = false;
      if (rafId !== null) cancelAnimationFrame(rafId);
      buffer = [];
      unlisten?.();
    };
  }, [dispatch]);
}
