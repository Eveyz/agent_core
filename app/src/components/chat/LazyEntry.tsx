import { useRef, useEffect, useState, startTransition, memo, RefObject } from 'react';
import { EntryRow } from './EntryRow';

interface LazyEntryProps {
  entryId: string;
  defaultModel: string;
  handleRetry: (id: string, text?: string) => void;
  scrollRef: RefObject<HTMLElement | null>;
  /** Render without waiting for IntersectionObserver (active bottom entries
   * and the full range participating in an older-history prepend). */
  forceVisible: boolean;
  /** Stable height lookup retained by the owning chat pane (read once on mount). */
  getInitialHeight?: (entryId: string) => number | undefined;
  /** Reports real layout height without forcing a parent re-render. */
  onHeightChange?: (entryId: string, height: number) => void;
  /** Fires once code highlighting and images in this mounted entry are ready. */
  onReady?: (entryId: string) => void;
  onSend?: (msg: string | { text: string }) => void;
}

const PLACEHOLDER_MIN_HEIGHT = 160;
// Generous pre-render buffer so fast macOS trackpad flicks rarely hit unmounted placeholders.
const ROOT_MARGIN = '1400px 0px 1400px 0px';

// ── Shared observer pools (1 observer per scroll root instead of 1 per entry) ──

type IntersectCallback = (isIntersecting: boolean) => void;
interface RootPool {
  observer: IntersectionObserver;
  callbacks: Map<Element, IntersectCallback>;
}

const intersectionPools = new WeakMap<Element, RootPool>();
let viewportPool: RootPool | null = null;

function createIntersectionPool(root: Element | null): RootPool {
  const callbacks = new Map<Element, IntersectCallback>();
  const observer = new IntersectionObserver(
    (entries) => {
      for (const e of entries) {
        if (e.target) {
          callbacks.get(e.target)?.(e.isIntersecting);
        } else {
          for (const cb of callbacks.values()) cb(e.isIntersecting);
        }
      }
    },
    { root, rootMargin: ROOT_MARGIN, threshold: 0 },
  );
  return { observer, callbacks };
}

function observeIntersection(
  root: Element | null,
  el: Element,
  cb: IntersectCallback,
): () => void {
  let pool: RootPool;
  if (root) {
    let existing = intersectionPools.get(root);
    if (!existing) {
      existing = createIntersectionPool(root);
      intersectionPools.set(root, existing);
    }
    pool = existing;
  } else {
    if (!viewportPool) {
      viewportPool = createIntersectionPool(null);
    }
    pool = viewportPool;
  }
  pool.callbacks.set(el, cb);
  pool.observer.observe(el);
  return () => {
    pool.callbacks.delete(el);
    pool.observer.unobserve(el);
    if (pool.callbacks.size === 0) {
      pool.observer.disconnect();
      if (root) {
        intersectionPools.delete(root);
      } else if (viewportPool === pool) {
        viewportPool = null;
      }
    }
  };
}

type ResizeCallback = (height: number) => void;
const resizeCallbacks = new Map<Element, ResizeCallback>();
let sharedResizeObserver: ResizeObserver | null = null;

function observeResize(el: Element, cb: ResizeCallback): () => void {
  if (!sharedResizeObserver) {
    sharedResizeObserver = new ResizeObserver((entries) => {
      for (const entry of entries) {
        if (entry.contentRect.height > 0) {
          if (entry.target) {
            resizeCallbacks.get(entry.target)?.(entry.contentRect.height);
          } else {
            for (const listener of resizeCallbacks.values()) {
              listener(entry.contentRect.height);
            }
          }
        }
      }
    });
  }
  resizeCallbacks.set(el, cb);
  sharedResizeObserver.observe(el);
  return () => {
    resizeCallbacks.delete(el);
    sharedResizeObserver?.unobserve(el);
    if (resizeCallbacks.size === 0 && sharedResizeObserver) {
      sharedResizeObserver.disconnect();
      sharedResizeObserver = null;
    }
  };
}

/**
 * Lazily mounts EntryRow only when it is near the viewport.
 * Uses shared IntersectionObserver & ResizeObserver pools and disconnects
 * ready-check MutationObservers immediately upon settlement.
 */
export const LazyEntry = memo(function LazyEntry({
  entryId,
  defaultModel,
  handleRetry,
  scrollRef,
  forceVisible,
  getInitialHeight,
  onHeightChange,
  onReady,
  onSend,
}: LazyEntryProps) {
  const wrapperRef = useRef<HTMLDivElement | null>(null);
  const measuredHeight = useRef<number | null>(null);
  if (measuredHeight.current === null) {
    measuredHeight.current = getInitialHeight?.(entryId) ?? PLACEHOLDER_MIN_HEIGHT;
  }
  const [nearViewport, setNearViewport] = useState(forceVisible);
  const visible = forceVisible || nearViewport;

  const observedRootRef = useRef<Element | null | undefined>(undefined);
  const unobserveRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    const el = wrapperRef.current;
    if (!el) return;
    // Read scrollRef.current after commit so initial mount joins the .chat-history
    // observer pool instead of falling back to the window viewport pool, and only
    // rebind if the actual root DOM node changes (never on fresh ref wrapper objects).
    const scrollRoot = scrollRef.current ?? null;
    if (observedRootRef.current === scrollRoot) return;
    unobserveRef.current?.();
    observedRootRef.current = scrollRoot;
    unobserveRef.current = observeIntersection(scrollRoot, el, (isIntersecting) => {
      startTransition(() => {
        setNearViewport(isIntersecting);
      });
    });
  });

  useEffect(() => () => {
    unobserveRef.current?.();
    unobserveRef.current = null;
    observedRootRef.current = undefined;
  }, []);

  useEffect(() => {
    if (!visible || !wrapperRef.current) return;
    const wrapper = wrapperRef.current;
    const unobserveResize = observeResize(wrapper, (height) => {
      measuredHeight.current = height;
      onHeightChange?.(entryId, height);
    });

    // Only attach MutationObserver/load listeners when an onReady callback is
    // requested AND the subtree is not already settled. Disconnect immediately
    // once ready so streaming mutations never trigger observer overhead.
    if (!onReady) {
      return unobserveResize;
    }

    const isSettled = () => {
      if (wrapper.querySelector('[data-highlight-loading="true"]')) return false;
      const images = wrapper.querySelectorAll('img');
      for (let i = 0; i < images.length; i++) {
        if (!images[i].complete) return false;
      }
      return true;
    };

    if (isSettled()) {
      onReady(entryId);
      return unobserveResize;
    }

    let ready = false;
    let mutations: MutationObserver | null = null;
    const cleanupReadyWatchers = () => {
      if (mutations) {
        mutations.disconnect();
        mutations = null;
      }
      wrapper.removeEventListener('load', checkReady, true);
      wrapper.removeEventListener('error', checkReady, true);
    };
    const checkReady = () => {
      if (ready) return;
      if (isSettled()) {
        ready = true;
        cleanupReadyWatchers();
        onReady(entryId);
      }
    };
    mutations = new MutationObserver(checkReady);
    mutations.observe(wrapper, {
      attributes: true,
      attributeFilter: ['data-highlight-loading', 'src'],
      childList: true,
      subtree: true,
    });
    wrapper.addEventListener('load', checkReady, true);
    wrapper.addEventListener('error', checkReady, true);

    return () => {
      unobserveResize();
      cleanupReadyWatchers();
    };
  }, [entryId, onHeightChange, onReady, visible]);

  // Only apply `content-visibility: auto` to non-pinned historical entries
  // (never the active bottom/above-the-fold entries where `forceVisible` is true).
  const deferOffscreenRendering = visible && !forceVisible;
  const wrapperClassName = visible
    ? deferOffscreenRendering
      ? 'lazy-entry-mounted lazy-entry-deferred'
      : 'lazy-entry-mounted'
    : 'lazy-entry-placeholder';
  const wrapperStyle = visible
    ? deferOffscreenRendering
      ? ({ '--entry-intrinsic-height': `${Math.round(measuredHeight.current)}px` } as React.CSSProperties)
      : undefined
    : { minHeight: measuredHeight.current };

  return (
    <div
      ref={wrapperRef}
      data-entry-id={entryId}
      className={wrapperClassName}
      style={wrapperStyle}
    >
      {visible ? (
        <EntryRow
          entryId={entryId}
          defaultModel={defaultModel}
          handleRetry={handleRetry}
          onSend={onSend}
        />
      ) : null}
    </div>
  );
});
