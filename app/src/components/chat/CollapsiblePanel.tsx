import React, { useEffect, useRef, useState } from 'react';

export type CollapsiblePhase = 'closed' | 'entering' | 'open' | 'closing';

export interface CollapsiblePresence {
  /** True while the panel should remain in the DOM (entering, open, or closing). */
  mounted: boolean;
  /** Current lifecycle phase driving CSS `data-state`. */
  phase: CollapsiblePhase;
  /** True only when the panel opened from a closed state (suppresses initial-mount replay). */
  animateEnter: boolean;
  /** Attach to the `.collapsible-panel` grid container. */
  panelRef: React.RefObject<HTMLDivElement | null>;
}

/** Safety net slightly longer than the 180ms collapse CSS transition. */
export const COLLAPSE_FALLBACK_MS = 240;

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

/**
 * Keyboard activation helper for non-button disclosure triggers (`role="button"`).
 */
export function handleDisclosureKeyDown(
  e: React.KeyboardEvent,
  onToggle: () => void,
): void {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    onToggle();
  }
}

/**
 * Performance-first presence controller for collapsible disclosures:
 * - Lazy-mounts children only when opened (0 DOM nodes while collapsed).
 * - Keeps children mounted during the collapse transition so content never flashes empty.
 * - Unmounts children as soon as the CSS collapse finishes (via `CSSTransition.finished`,
 *   `transitionend`, or a short fallback timer) to reclaim DOM nodes and memoized buffers.
 * - Interruptible: reopening mid-collapse smoothly reverses back to open without remounting.
 * - Instant under `prefers-reduced-motion: reduce`.
 */
export function useCollapsiblePresence(open: boolean): CollapsiblePresence {
  const [prevOpen, setPrevOpen] = useState(open);
  const [phase, setPhase] = useState<CollapsiblePhase>(() => (open ? 'open' : 'closed'));
  const [animateEnter, setAnimateEnter] = useState(false);
  const panelRef = useRef<HTMLDivElement | null>(null);

  if (open !== prevOpen) {
    setPrevOpen(open);
    if (open) {
      if (phase === 'closed') {
        if (prefersReducedMotion()) {
          setAnimateEnter(false);
          setPhase('open');
        } else {
          setAnimateEnter(true);
          setPhase('entering');
        }
      } else if (phase === 'closing') {
        // Reverse smoothly from the current partial height.
        setPhase('open');
      }
    } else if (phase === 'open' || phase === 'entering') {
      setPhase(prefersReducedMotion() ? 'closed' : 'closing');
    }
  }

  // Commit the initial 0fr entering frame, then promote to open on the next animation frame.
  useEffect(() => {
    if (phase !== 'entering') return;
    const el = panelRef.current;
    if (el) {
      // Force style commit of the 0fr starting state on this single clicked panel
      // so Safari/WKWebView & Chromium both start the transition cleanly.
      void el.offsetHeight;
    }
    if (typeof requestAnimationFrame !== 'function') {
      setPhase('open');
      return;
    }
    const rafId = requestAnimationFrame(() => {
      setPhase('open');
    });
    return () => cancelAnimationFrame(rafId);
  }, [phase]);

  // Keep `inert` in sync and unmount cleanly once the collapse transition finishes.
  useEffect(() => {
    const el = panelRef.current;
    if (!el) return;

    const isClosing = phase === 'closing';
    if ('inert' in el) {
      (el as HTMLElement & { inert: boolean }).inert = isClosing;
    }
    if (!isClosing) return;

    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      setAnimateEnter(false);
      setPhase((curr) => (curr === 'closing' ? 'closed' : curr));
    };

    const onTransitionEnd = (event: TransitionEvent) => {
      if (event.target === el && event.propertyName === 'grid-template-rows') {
        finish();
      }
    };
    el.addEventListener('transitionend', onTransitionEnd);

    // Follow Web Animations CSSTransition completion when available.
    if (typeof el.getAnimations === 'function') {
      void getComputedStyle(el).gridTemplateRows;
      const transitions = el
        .getAnimations()
        .filter((anim) => typeof CSSTransition !== 'undefined' && anim instanceof CSSTransition);
      if (transitions.length > 0) {
        Promise.allSettled(transitions.map((t) => t.finished)).then(() => {
          finish();
        });
      }
    }

    const fallbackTimer = setTimeout(finish, COLLAPSE_FALLBACK_MS);
    return () => {
      finished = true;
      el.removeEventListener('transitionend', onTransitionEnd);
      clearTimeout(fallbackTimer);
      if ('inert' in el) {
        (el as HTMLElement & { inert: boolean }).inert = false;
      }
    };
  }, [phase]);

  return {
    mounted: phase !== 'closed',
    phase,
    animateEnter,
    panelRef,
  };
}

export function CollapsibleRegion({
  presence,
  className,
  children,
}: {
  presence: CollapsiblePresence;
  className?: string;
  children: React.ReactNode | (() => React.ReactNode);
}) {
  if (!presence.mounted) return null;

  const content = typeof children === 'function' ? children() : children;
  if (content === null || content === undefined || content === false) {
    return null;
  }

  return (
    <div
      ref={presence.panelRef}
      className={className ? `collapsible-panel ${className}` : 'collapsible-panel'}
      data-state={presence.phase}
      data-animate-enter={presence.animateEnter ? 'true' : undefined}
      aria-hidden={presence.phase === 'closing' ? true : undefined}
    >
      <div className="collapsible-panel-inner">{content}</div>
    </div>
  );
}

/**
 * Self-contained lazy-mounting animated disclosure body.
 * Pass a render function `() => <HeavyBody />` to avoid even allocating child
 * React elements while collapsed.
 */
export function CollapsiblePanel({
  open,
  className,
  children,
}: {
  open: boolean;
  className?: string;
  children: React.ReactNode | (() => React.ReactNode);
}) {
  const presence = useCollapsiblePresence(open);
  return (
    <CollapsibleRegion presence={presence} className={className}>
      {children}
    </CollapsibleRegion>
  );
}

export default CollapsiblePanel;
