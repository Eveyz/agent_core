import { useEffect, useRef, useCallback, useState, useLayoutEffect, type RefObject } from 'react';
import {
  decideStickAfterScroll,
  isNearBottom as isNearBottomMetrics,
  maxScrollTop as maxScrollTopMetrics,
  pinnedScrollTop,
} from './scrollPin';

interface UseAutoScrollOptions<
  T extends HTMLElement = HTMLElement,
  U extends HTMLElement = HTMLDivElement,
> {
  /** When these change, pin to bottom if stick-to-bottom is enabled (new message, session switch). */
  deps: unknown[];
  /** Used to distinguish content growth from intentional user scrolling. */
  isProcessing: boolean;
  /** When this key changes (e.g. activeSessionId), synchronously re-enable stick-to-bottom before paint. */
  resetKey?: unknown;
  /** Optional external refs (for tests or shared scroll handles). */
  scrollRef?: RefObject<T | null>;
  contentRef?: RefObject<U | null>;
}

function maxScrollTop(el: HTMLElement): number {
  return maxScrollTopMetrics(el.scrollHeight, el.clientHeight);
}

function isNearBottom(el: HTMLElement): boolean {
  return isNearBottomMetrics(el.scrollTop, el.scrollHeight, el.clientHeight);
}

/**
 * Stick-to-bottom scrolling for chat history panes.
 *
 * Keeps ResizeObserver and passive scroll/wheel/touch listeners stably attached
 * across `deps` and `isProcessing` changes — only re-binding when the actual
 * underlying DOM element mounts or swaps.
 */
export function useAutoScroll<
  T extends HTMLElement,
  U extends HTMLElement = HTMLDivElement,
>(options: UseAutoScrollOptions<T, U>) {
  const { deps, isProcessing, resetKey } = options;
  const internalScrollRef = useRef<T | null>(null);
  const internalContentRef = useRef<U | null>(null);
  const scrollRef = options.scrollRef ?? internalScrollRef;
  const contentRef = options.contentRef ?? internalContentRef;

  const isProcessingRef = useRef(isProcessing);
  isProcessingRef.current = isProcessing;

  const [isAtBottom, setIsAtBottom] = useState(true);
  const isAtBottomRef = useRef(true);
  const setIsAtBottomIfChanged = useCallback((next: boolean) => {
    if (isAtBottomRef.current !== next) {
      isAtBottomRef.current = next;
      setIsAtBottom(next);
    }
  }, []);

  /** When true, keep the viewport pinned to the latest content. */
  const stickToBottom = useRef(true);
  /** Suppress scroll-listener side effects while we pin programmatically. */
  const programmaticScroll = useRef(false);
  const clearProgrammaticRaf = useRef<number | null>(null);
  const clearSmoothCleanup = useRef<(() => void) | null>(null);
  /** Coalesce synchronous ResizeObserver bursts into one pre-paint microtask pin (0-frame lag). */
  const resizePinQueued = useRef(false);

  const attachedContentElRef = useRef<U | null>(null);
  const cleanupContentObserverRef = useRef<(() => void) | null>(null);
  const attachedScrollElRef = useRef<T | null>(null);
  const cleanupScrollListenersRef = useRef<(() => void) | null>(null);

  const markProgrammatic = useCallback((smooth = false) => {
    programmaticScroll.current = true;
    if (clearProgrammaticRaf.current != null) {
      cancelAnimationFrame(clearProgrammaticRaf.current);
      clearProgrammaticRaf.current = null;
    }
    if (clearSmoothCleanup.current != null) {
      clearSmoothCleanup.current();
      clearSmoothCleanup.current = null;
    }
    if (smooth) {
      const el = scrollRef.current;
      let timerId: ReturnType<typeof setTimeout> | null = null;
      const done = () => {
        programmaticScroll.current = false;
        if (timerId != null) {
          clearTimeout(timerId);
          timerId = null;
        }
        el?.removeEventListener('scrollend', done);
        if (clearSmoothCleanup.current === cleanup) {
          clearSmoothCleanup.current = null;
        }
      };
      const cleanup = () => {
        if (timerId != null) {
          clearTimeout(timerId);
          timerId = null;
        }
        el?.removeEventListener('scrollend', done);
      };
      clearSmoothCleanup.current = cleanup;
      el?.addEventListener('scrollend', done, { once: true });
      timerId = setTimeout(done, 360);
      return;
    }
    // Single rAF clear: programmatic scroll events fire before the next frame's paint.
    clearProgrammaticRaf.current = requestAnimationFrame(() => {
      programmaticScroll.current = false;
      clearProgrammaticRaf.current = null;
    });
  }, [scrollRef]);

  /** Button visibility is geometric only — independent of stick-to-bottom. */
  const syncAtBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;
    setIsAtBottomIfChanged(isNearBottom(el));
  }, [scrollRef, setIsAtBottomIfChanged]);

  const pinToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;
    markProgrammatic();
    el.scrollTop = maxScrollTop(el);
    setIsAtBottomIfChanged(true);
  }, [scrollRef, markProgrammatic, setIsAtBottomIfChanged]);

  const scrollToBottom = useCallback((behavior: ScrollBehavior = 'auto') => {
    stickToBottom.current = true;
    setIsAtBottomIfChanged(true);

    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;

    const top = maxScrollTop(el);
    if (behavior === 'auto' || behavior === 'instant') {
      markProgrammatic(false);
      el.scrollTop = top;
    } else {
      markProgrammatic(true);
      el.scrollTo({ top, behavior: 'smooth' });
    }
  }, [scrollRef, markProgrammatic, setIsAtBottomIfChanged]);

  const applyPin = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const { scrollTop, scrollHeight, clientHeight } = el;
    if (clientHeight === 0) return;
    const next = pinnedScrollTop(
      scrollTop,
      scrollHeight,
      clientHeight,
      stickToBottom.current,
    );
    if (next != null) {
      markProgrammatic();
      el.scrollTop = next;
    }
    const effectiveScrollTop = next ?? scrollTop;
    setIsAtBottomIfChanged(isNearBottomMetrics(effectiveScrollTop, scrollHeight, clientHeight));
  }, [scrollRef, markProgrammatic, setIsAtBottomIfChanged]);

  const applyPinRef = useRef(applyPin);
  applyPinRef.current = applyPin;
  const prevResetKeyRef = useRef(resetKey);

  // Non-streaming updates (new entry, session switch, stream end): pin once in layout.
  useLayoutEffect(() => {
    if (resetKey !== undefined && prevResetKeyRef.current !== resetKey) {
      prevResetKeyRef.current = resetKey;
      stickToBottom.current = true;
    }
    if (stickToBottom.current) {
      pinToBottom();
    } else {
      syncAtBottom();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, isProcessing, resetKey]);

  // Attach ResizeObserver to `contentRef.current` whenever the DOM node mounts or swaps.
  // Checking DOM identity per render costs a single pointer compare and handles conditionally
  // mounted containers (e.g. loading -> ready) even when `deps` didn't change.
  useEffect(() => {
    const content = contentRef.current;
    if (content === attachedContentElRef.current) return;

    cleanupContentObserverRef.current?.();
    cleanupContentObserverRef.current = null;
    attachedContentElRef.current = content;

    if (!content || typeof ResizeObserver === 'undefined') return;

    let disposed = false;
    const schedulePin = () => {
      if (resizePinQueued.current) return;
      resizePinQueued.current = true;
      queueMicrotask(() => {
        resizePinQueued.current = false;
        if (disposed) return;
        applyPinRef.current();
      });
    };
    const ro = new ResizeObserver(schedulePin);
    ro.observe(content);
    cleanupContentObserverRef.current = () => {
      disposed = true;
      ro.disconnect();
      resizePinQueued.current = false;
    };
  });

  // Attach passive scroll/wheel/touch listeners to `scrollRef.current` whenever the DOM node mounts or swaps.
  useEffect(() => {
    const el = scrollRef.current;
    if (el === attachedScrollElRef.current) return;

    cleanupScrollListenersRef.current?.();
    cleanupScrollListenersRef.current = null;
    attachedScrollElRef.current = el;

    if (!el) return;

    let touchLastY: number | null = null;
    let scrollRafId: number | null = null;

    const leaveBottom = () => {
      if (!stickToBottom.current) return;
      stickToBottom.current = false;
      setIsAtBottomIfChanged(isNearBottom(el));
    };

    const evaluateScroll = () => {
      scrollRafId = null;
      if (programmaticScroll.current) return;
      const next = decideStickAfterScroll(
        el.scrollTop,
        el.scrollHeight,
        el.clientHeight,
        stickToBottom.current,
        isProcessingRef.current,
      );
      if (!next) return;
      stickToBottom.current = next.stickToBottom;
      setIsAtBottomIfChanged(next.isAtBottom);
    };

    const handleScroll = () => {
      if (programmaticScroll.current || scrollRafId != null) return;
      scrollRafId = requestAnimationFrame(evaluateScroll);
    };

    const handleWheel = (e: WheelEvent) => {
      if (e.deltaY < 0) leaveBottom();
    };

    const handleTouchStart = (e: TouchEvent) => {
      touchLastY = e.touches[0]?.clientY ?? null;
    };

    const handleTouchMove = (e: TouchEvent) => {
      const y = e.touches[0]?.clientY;
      if (y == null || touchLastY == null) return;
      if (y - touchLastY > 4) leaveBottom();
      touchLastY = y;
    };

    const handleTouchEnd = () => {
      touchLastY = null;
    };

    el.addEventListener('scroll', handleScroll, { passive: true });
    el.addEventListener('wheel', handleWheel, { passive: true });
    el.addEventListener('touchstart', handleTouchStart, { passive: true });
    el.addEventListener('touchmove', handleTouchMove, { passive: true });
    el.addEventListener('touchend', handleTouchEnd, { passive: true });
    el.addEventListener('touchcancel', handleTouchEnd, { passive: true });

    cleanupScrollListenersRef.current = () => {
      if (scrollRafId != null) {
        cancelAnimationFrame(scrollRafId);
        scrollRafId = null;
      }
      el.removeEventListener('scroll', handleScroll);
      el.removeEventListener('wheel', handleWheel);
      el.removeEventListener('touchstart', handleTouchStart);
      el.removeEventListener('touchmove', handleTouchMove);
      el.removeEventListener('touchend', handleTouchEnd);
      el.removeEventListener('touchcancel', handleTouchEnd);
    };
  });

  // Guaranteed unmount cleanup for observers, listeners, rAF, and smooth scrollend.
  useEffect(() => () => {
    cleanupContentObserverRef.current?.();
    cleanupContentObserverRef.current = null;
    attachedContentElRef.current = null;
    cleanupScrollListenersRef.current?.();
    cleanupScrollListenersRef.current = null;
    attachedScrollElRef.current = null;
    if (clearProgrammaticRaf.current != null) {
      cancelAnimationFrame(clearProgrammaticRaf.current);
      clearProgrammaticRaf.current = null;
    }
    if (clearSmoothCleanup.current != null) {
      clearSmoothCleanup.current();
      clearSmoothCleanup.current = null;
    }
  }, []);

  return { scrollRef, contentRef, scrollToBottom, isAtBottom };
}
