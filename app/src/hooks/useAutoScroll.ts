import { useEffect, useRef, useCallback, useState, useLayoutEffect } from 'react';
import {
  decideStickAfterScroll,
  isNearBottom as isNearBottomMetrics,
  maxScrollTop as maxScrollTopMetrics,
  pinnedScrollTop,
} from './scrollPin';

interface UseAutoScrollOptions {
  /** When these change, pin to bottom if stick-to-bottom is enabled (new message, session switch). */
  deps: unknown[];
  /** Used to distinguish content growth from intentional user scrolling. */
  isProcessing: boolean;
}

function maxScrollTop(el: HTMLElement): number {
  return maxScrollTopMetrics(el.scrollHeight, el.clientHeight);
}

function isNearBottom(el: HTMLElement): boolean {
  return isNearBottomMetrics(el.scrollTop, el.scrollHeight, el.clientHeight);
}

/**
 * Stick-to-bottom scrolling for the chat history pane.
 *
 * Important edge cases this handles:
 * - Never assign `scrollTop = scrollHeight` (can overshoot); always clamp to maxScroll.
 * - Correct BOTH undershoot (content grew) and overshoot (content shrank after
 *   markdown/code remounts). Undershoot-only left a blank viewport until the
 *   user nudged the scrollbar.
 * - Do not infer "user scrolled up" from scrollTop deltas — height shrinks
 *   look identical to scrolling up and falsely disable sticking.
 * - Ignore scroll events caused by our own programmatic pins.
 * - Keep `isAtBottom` geometric (distance from bottom), never couple it to
 *   stick-to-bottom. Wheel-up releases follow, but must not force-show the
 *   jump button when the viewport is still near the latest content.
 * - Wheel/touch-up releases stick immediately; scroll must not re-stick while
 *   still in the soft near zone (that felt like "too much gravity" during stream).
 */
export function useAutoScroll<
  T extends HTMLElement,
  U extends HTMLElement = HTMLDivElement,
>(options: UseAutoScrollOptions) {
  const { deps, isProcessing } = options;
  const scrollRef = useRef<T | null>(null);
  const contentRef = useRef<U | null>(null);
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
  const clearSmoothTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** Coalesce synchronous ResizeObserver bursts into one pre-paint microtask pin (0-frame lag). */
  const resizePinQueued = useRef(false);

  const markProgrammatic = useCallback((smooth = false) => {
    programmaticScroll.current = true;
    if (clearProgrammaticRaf.current != null) {
      cancelAnimationFrame(clearProgrammaticRaf.current);
      clearProgrammaticRaf.current = null;
    }
    if (clearSmoothTimer.current != null) {
      clearTimeout(clearSmoothTimer.current);
      clearSmoothTimer.current = null;
    }
    if (smooth) {
      const el = scrollRef.current;
      const done = () => {
        programmaticScroll.current = false;
        if (clearSmoothTimer.current != null) {
          clearTimeout(clearSmoothTimer.current);
          clearSmoothTimer.current = null;
        }
        el?.removeEventListener('scrollend', done);
      };
      el?.addEventListener('scrollend', done, { once: true });
      clearSmoothTimer.current = setTimeout(done, 360);
      return;
    }
    // Single rAF clear: programmatic scroll events fire before the next frame's paint.
    clearProgrammaticRaf.current = requestAnimationFrame(() => {
      programmaticScroll.current = false;
      clearProgrammaticRaf.current = null;
    });
  }, []);

  /** Button visibility is geometric only — independent of stick-to-bottom. */
  const syncAtBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;
    setIsAtBottomIfChanged(isNearBottom(el));
  }, [setIsAtBottomIfChanged]);

  const pinToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;
    markProgrammatic();
    el.scrollTop = maxScrollTop(el);
    setIsAtBottomIfChanged(true);
  }, [markProgrammatic, setIsAtBottomIfChanged]);

  const scrollToBottom = useCallback((behavior: ScrollBehavior = 'auto') => {
    // Always re-enable stick first so a no-op (ref not mounted yet, e.g.
    // EmptyState → ChatArea) still leaves stick on for the next layout pin.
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
  }, [markProgrammatic, setIsAtBottomIfChanged]);

  const applyPin = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    // Read layout metrics once before mutating scrollTop so we never trigger
    // a write-then-read forced synchronous reflow on streaming frames.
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
  }, [markProgrammatic, setIsAtBottomIfChanged]);

  // Non-streaming updates (new entry, session switch, stream end): pin once in layout.
  // If the user has left the bottom, still refresh the jump-button flag from geometry
  // so a stale isAtBottom=false cannot outlive being visually docked.
  useLayoutEffect(() => {
    if (stickToBottom.current) {
      pinToBottom();
    } else {
      syncAtBottom();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, isProcessing]);

  // Content height changes during streaming or markdown/code settlement fire
  // ResizeObserver *after* layout and *before* paint. Coalescing via microtask
  // pins scrollTop in the SAME frame (0-frame lag) instead of deferring to rAF #2.
  useEffect(() => {
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === 'undefined') return;
    let disposed = false;
    const schedulePin = () => {
      if (resizePinQueued.current) return;
      resizePinQueued.current = true;
      queueMicrotask(() => {
        resizePinQueued.current = false;
        if (disposed) return;
        applyPin();
      });
    };
    const ro = new ResizeObserver(schedulePin);
    ro.observe(content);
    return () => {
      disposed = true;
      ro.disconnect();
      resizePinQueued.current = false;
    };
    // Re-attach when the chat pane remounts (EmptyState → ChatArea / session switch).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [applyPin, ...deps]);

  useEffect(() => () => {
    if (clearProgrammaticRaf.current != null) {
      cancelAnimationFrame(clearProgrammaticRaf.current);
      clearProgrammaticRaf.current = null;
    }
    if (clearSmoothTimer.current != null) {
      clearTimeout(clearSmoothTimer.current);
      clearSmoothTimer.current = null;
    }
  }, []);

  // User intent + near-bottom tracking.
  // Re-bind when processing/deps change so the listener attaches after EmptyState → ChatArea.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;

    let touchLastY: number | null = null;
    let scrollRafId: number | null = null;

    // Release auto-follow only. Skip layout reads once stickToBottom is already
    // false so continued upward trackpad scrolling pays zero sync layout cost.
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
        isProcessing,
      );
      if (!next) return;
      stickToBottom.current = next.stickToBottom;
      setIsAtBottomIfChanged(next.isAtBottom);
    };

    // Coalesce high-frequency 120Hz trackpad scroll events to 1 rAF check per frame.
    const handleScroll = () => {
      if (programmaticScroll.current || scrollRafId != null) return;
      scrollRafId = requestAnimationFrame(evaluateScroll);
    };

    // Wheel up is the reliable "user wants to leave the bottom" signal.
    // Do not use scrollTop deltas — height shrinks look identical to scrolling up.
    const handleWheel = (e: WheelEvent) => {
      if (e.deltaY < 0) leaveBottom();
    };

    const handleTouchStart = (e: TouchEvent) => {
      touchLastY = e.touches[0]?.clientY ?? null;
    };

    const handleTouchMove = (e: TouchEvent) => {
      // Finger moving down → content scrolls up. Release stick immediately;
      // waiting for the soft threshold fails while the stream pin loop fights.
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

    return () => {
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
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isProcessing, ...deps]);

  return { scrollRef, contentRef, scrollToBottom, isAtBottom };
}
