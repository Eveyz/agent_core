import { RefObject, useState, memo, useRef, useLayoutEffect, useEffect, useCallback, useMemo } from 'react';
import { useSelector, shallowEqual } from 'react-redux';
import { RootState } from '../../store';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import { LazyEntry } from '../chat/LazyEntry';
import { loadMorePrompts, selectActiveBtwEntries } from '../../features/chat/chatSlice';
import { fetchOlderPrompts } from '../../features/project/projectSlice';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  entriesThroughAnchor,
  PrependScrollAnchor,
} from './prependScrollAnchor';

const PREPEND_PREPARE_THRESHOLD_PX = 800;
const SCROLL_IDLE_FALLBACK_MS = 120;
const EMPTY_FORCE_MOUNT = new Set<string>();

interface ChatAreaProps {
  entryIds: string[];
  defaultModel: string;
  isProcessing: boolean;
  scrollRef: RefObject<HTMLDivElement | null>;
  contentRef: RefObject<HTMLDivElement | null>;
  isAtBottom: boolean;
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  handleRetry: (id: string, text?: string) => void;
  onSend: (msg: string | { text: string }) => void;
}

export const ChatArea = memo(function ChatArea({
  entryIds,
  defaultModel,
  isProcessing,
  scrollRef,
  contentRef,
  isAtBottom,
  scrollToBottom,
  handleRetry,
  onSend,
}: ChatAreaProps) {
  const dispatch = useAppDispatch();
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const btwEntries = useSelector(selectActiveBtwEntries, shallowEqual);
  const allPrompts = useSelector((state: RootState) => state.chat.allPrompts[activeSessionId ?? '']);
  const visiblePromptsCount = useSelector((state: RootState) => state.chat.visiblePromptsCount[activeSessionId ?? '']);
  const hasMoreRemote = useSelector((state: RootState) => Boolean(state.chat.hasMorePrompts?.[activeSessionId ?? '']));
  const oldestTurnIndex = useSelector((state: RootState) => state.chat.oldestTurnIndex?.[activeSessionId ?? ''] ?? null);
  const loadingOlderRemote = useSelector((state: RootState) => Boolean(state.chat.loadingOlderPrompts?.[activeSessionId ?? '']));
  const [isLoadingOlder, setIsLoadingOlder] = useState(false);
  const isLoadingOlderRef = useRef(false);
  isLoadingOlderRef.current = isLoadingOlder;
  const prependAnchorRef = useRef(new PrependScrollAnchor());
  const entriesBeforePrependRef = useRef<Set<string> | null>(null);
  const seenPrependedEntriesRef = useRef(new Set<string>());
  const pendingReadyEntriesRef = useRef<Set<string> | null>(null);
  const entryHeightLedgerRef = useRef(new Map<string, number>());
  const settleFramesRef = useRef<number[]>([]);
  const layoutRevisionRef = useRef(0);
  const pendingPrependRef = useRef(false);
  const scrollIdleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const restoreAnchor = useCallback(() => {
    const scrollEl = scrollRef.current;
    if (!scrollEl) return;
    prependAnchorRef.current.restore(scrollEl);
  }, [scrollRef]);

  const cancelSettleFrames = useCallback(() => {
    for (const frame of settleFramesRef.current) cancelAnimationFrame(frame);
    settleFramesRef.current = [];
  }, []);

  const cancelPendingPrepend = useCallback(() => {
    pendingPrependRef.current = false;
    if (scrollIdleTimerRef.current !== null) {
      clearTimeout(scrollIdleTimerRef.current);
      scrollIdleTimerRef.current = null;
    }
  }, []);

  const finishInitialPrependLayout = useCallback(() => {
    cancelSettleFrames();
    const expectedRevision = layoutRevisionRef.current;
    const first = requestAnimationFrame(() => {
      if (layoutRevisionRef.current !== expectedRevision) {
        finishInitialPrependLayout();
        return;
      }
      restoreAnchor();
      const second = requestAnimationFrame(() => {
        if (layoutRevisionRef.current !== expectedRevision) {
          finishInitialPrependLayout();
          return;
        }
        restoreAnchor();
        settleFramesRef.current = [];
        pendingReadyEntriesRef.current = null;
        entriesBeforePrependRef.current = null;
        seenPrependedEntriesRef.current.clear();
        prependAnchorRef.current.cancel();
        setIsLoadingOlder(false);
      });
      settleFramesRef.current = [second];
    });
    settleFramesRef.current = [first];
  }, [cancelSettleFrames, restoreAnchor]);

  const scheduleInitialPrependSettle = useCallback(() => {
    if (!isLoadingOlder || pendingReadyEntriesRef.current?.size !== 0) return;
    finishInitialPrependLayout();
  }, [finishInitialPrependLayout, isLoadingOlder]);

  const handleEntryHeightChange = useCallback((entryId: string, height: number) => {
    entryHeightLedgerRef.current.set(entryId, height);
  }, []);

  const handleEntryReady = useCallback((entryId: string) => {
    const pending = pendingReadyEntriesRef.current;
    if (!pending?.delete(entryId) || pending.size !== 0) return;
    scheduleInitialPrependSettle();
  }, [scheduleInitialPrependSettle]);

  // Correct before paint whenever prepended entries land in the DOM.
  useLayoutEffect(() => {
    if (!prependAnchorRef.current.isActive()) return;
    if (isLoadingOlder) {
      const before = entriesBeforePrependRef.current ?? new Set<string>();
      const pending = pendingReadyEntriesRef.current ?? new Set<string>();
      for (const entryId of entryIds) {
        if (!before.has(entryId) && !seenPrependedEntriesRef.current.has(entryId)) {
          seenPrependedEntriesRef.current.add(entryId);
          pending.add(entryId);
        }
      }
      if (pending.size > 0) pendingReadyEntriesRef.current = pending;
    }
    restoreAnchor();
    if (pendingReadyEntriesRef.current !== null) {
      scheduleInitialPrependSettle();
    }
  }, [entryIds, isLoadingOlder, restoreAnchor, scheduleInitialPrependSettle]);

  // Keep correcting while the user is idle at the prepend boundary. Only observe
  // content resizes while a prepend transaction is active so normal scrolling
  // and streaming pay zero duplicate ResizeObserver cost.
  useEffect(() => {
    if (!isLoadingOlder) return;
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (!prependAnchorRef.current.isActive()) return;
      layoutRevisionRef.current += 1;
      // ResizeObserver is delivered after layout and before paint. Correcting
      // here prevents a displaced frame from ever becoming visible.
      restoreAnchor();
      if (pendingReadyEntriesRef.current?.size === 0) {
        scheduleInitialPrependSettle();
      }
    });
    ro.observe(content);

    return () => {
      ro.disconnect();
    };
  }, [contentRef, isLoadingOlder, restoreAnchor, scheduleInitialPrependSettle]);

  useEffect(() => () => cancelSettleFrames(), [cancelSettleFrames]);

  useEffect(() => {
    prependAnchorRef.current.cancel();
    entriesBeforePrependRef.current = null;
    seenPrependedEntriesRef.current.clear();
    pendingReadyEntriesRef.current = null;
    entryHeightLedgerRef.current.clear();
    cancelPendingPrepend();
    cancelSettleFrames();
    setIsLoadingOlder(false);
  }, [activeSessionId, cancelPendingPrepend, cancelSettleFrames]);

  const forceMountIds = useMemo(
    () => isLoadingOlder
      ? entriesThroughAnchor(entryIds, prependAnchorRef.current.anchorId())
      : EMPTY_FORCE_MOUNT,
    [entryIds, isLoadingOlder],
  );

  const cancelPrependPreservation = useCallback(() => {
    if (!prependAnchorRef.current.isActive() && !isLoadingOlderRef.current) return;
    prependAnchorRef.current.cancel();
    entriesBeforePrependRef.current = null;
    seenPrependedEntriesRef.current.clear();
    pendingReadyEntriesRef.current = null;
    cancelSettleFrames();
    setIsLoadingOlder(false);
  }, [cancelSettleFrames]);

  useEffect(() => {
    if (isProcessing) {
      cancelPendingPrepend();
      cancelPrependPreservation();
    }
  }, [cancelPendingPrepend, cancelPrependPreservation, isProcessing]);

  const hasHiddenLocalPrompts = visiblePromptsCount < (allPrompts?.length ?? 0);
  const canFetchRemoteOlder = hasMoreRemote && oldestTurnIndex !== null && !loadingOlderRemote;
  const hasMorePrompts = hasHiddenLocalPrompts || canFetchRemoteOlder;

  // Check pure JS guards BEFORE touching target.scrollTop so normal scrolling
  // when all prompts are already loaded triggers zero layout reads.
  const canPrepend = useCallback((target: HTMLDivElement) => (
    hasMorePrompts &&
    !isLoadingOlder &&
    !isProcessing &&
    Boolean(activeSessionId) &&
    entryIds.length > 0 &&
    target.scrollTop <= PREPEND_PREPARE_THRESHOLD_PX
  ), [
    activeSessionId,
    entryIds.length,
    hasMorePrompts,
    isLoadingOlder,
    isProcessing,
  ]);

  const commitPendingPrepend = useCallback(() => {
    if (!pendingPrependRef.current) return;
    const target = scrollRef.current;
    cancelPendingPrepend();
    if (!target || !canPrepend(target) || !activeSessionId) return;

    const anchorId = entryIds[0];
    if (!prependAnchorRef.current.capture(target, anchorId)) return;
    entriesBeforePrependRef.current = new Set(entryIds);
    pendingReadyEntriesRef.current = null;
    cancelSettleFrames();
    setIsLoadingOlder(true);
    if (hasHiddenLocalPrompts) {
      dispatch(loadMorePrompts({ sessionId: activeSessionId }));
    } else if (canFetchRemoteOlder && oldestTurnIndex !== null) {
      void dispatch(
        fetchOlderPrompts({
          sessionId: activeSessionId,
          beforeTurnIndex: oldestTurnIndex,
        }),
      ).then((result) => {
        if (
          !fetchOlderPrompts.fulfilled.match(result) ||
          (result.payload.prompts?.length ?? 0) === 0
        ) {
          cancelPrependPreservation();
        }
      });
    }
  }, [
    activeSessionId,
    canFetchRemoteOlder,
    cancelPendingPrepend,
    cancelPrependPreservation,
    cancelSettleFrames,
    canPrepend,
    dispatch,
    entryIds,
    hasHiddenLocalPrompts,
    oldestTurnIndex,
    scrollRef,
  ]);

  const schedulePendingPrepend = useCallback(() => {
    pendingPrependRef.current = true;
    if (scrollIdleTimerRef.current !== null) {
      clearTimeout(scrollIdleTimerRef.current);
    }
    scrollIdleTimerRef.current = setTimeout(() => {
      scrollIdleTimerRef.current = null;
      commitPendingPrepend();
    }, SCROLL_IDLE_FALLBACK_MS);
  }, [commitPendingPrepend]);

  useEffect(() => {
    const target = scrollRef.current;
    if (!target) return;
    const handleScrollEnd = () => commitPendingPrepend();
    target.addEventListener('scrollend', handleScrollEnd);
    return () => {
      target.removeEventListener('scrollend', handleScrollEnd);
      // A changed callback means its captured session/list state is stale.
      cancelPendingPrepend();
    };
  }, [cancelPendingPrepend, commitPendingPrepend, scrollRef]);

  useEffect(() => () => cancelPendingPrepend(), [cancelPendingPrepend]);

  const handleScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    if (!hasMorePrompts && !pendingPrependRef.current) return;
    const target = e.currentTarget;
    if (!canPrepend(target)) {
      if (pendingPrependRef.current) cancelPendingPrepend();
      return;
    }
    schedulePendingPrepend();
  }, [canPrepend, cancelPendingPrepend, hasMorePrompts, schedulePendingPrepend]);

  const handleMovingScrollIntent = useCallback(() => {
    if (prependAnchorRef.current.isActive() || isLoadingOlderRef.current) {
      cancelPrependPreservation();
    }
    if (!hasMorePrompts) {
      if (pendingPrependRef.current) cancelPendingPrepend();
      return;
    }
    const target = scrollRef.current;
    if (target && canPrepend(target)) {
      schedulePendingPrepend();
    } else if (pendingPrependRef.current) {
      cancelPendingPrepend();
    }
  }, [canPrepend, cancelPendingPrepend, cancelPrependPreservation, hasMorePrompts, schedulePendingPrepend, scrollRef]);

  // Attach wheel & touchmove as passive native listeners so macOS WKWebView
  // keeps trackpad scrolling on the 120Hz compositor thread without waiting on JS.
  useEffect(() => {
    const target = scrollRef.current;
    if (!target) return;
    target.addEventListener('wheel', handleMovingScrollIntent, { passive: true });
    target.addEventListener('touchmove', handleMovingScrollIntent, { passive: true });
    return () => {
      target.removeEventListener('wheel', handleMovingScrollIntent);
      target.removeEventListener('touchmove', handleMovingScrollIntent);
    };
  }, [handleMovingScrollIntent, scrollRef]);

  const handlePointerDown = useCallback(() => {
    if (pendingPrependRef.current) cancelPendingPrepend();
    cancelPrependPreservation();
  }, [cancelPendingPrepend, cancelPrependPreservation]);

  const handleScrollKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    if (
      [
        'ArrowUp',
        'ArrowDown',
        'PageUp',
        'PageDown',
        'Home',
        'End',
        ' ',
      ].includes(event.key)
    ) {
      handleMovingScrollIntent();
    }
  }, [handleMovingScrollIntent]);

  return (
    <div className="chat-container">
      <div
        className="chat-history"
        ref={scrollRef}
        onScroll={handleScroll}
        onPointerDown={handlePointerDown}
        onKeyDown={handleScrollKeyDown}
      >
        {isLoadingOlder && (
          <div className="chat-history-load-older" aria-hidden>
            <div className="loader-spinner" />
          </div>
        )}
        <div ref={contentRef} className="chat-history-content">
          {entryIds.map((id, index) => (
            <LazyEntry
              key={id}
              entryId={id}
              defaultModel={defaultModel}
              handleRetry={handleRetry}
              isProcessing={isProcessing}
              scrollRef={scrollRef}
              forceVisible={forceMountIds.has(id) || index >= entryIds.length - 3}
              estimatedHeight={entryHeightLedgerRef.current.get(id)}
              onHeightChange={handleEntryHeightChange}
              onReady={isLoadingOlder ? handleEntryReady : undefined}
              onSend={onSend}
            />
          ))}

          {btwEntries.map((e) => (
            <div key={e.id} style={{
              alignSelf: 'center',
              maxWidth: '80%',
              padding: '8px 12px',
              borderRadius: 8,
              border: '1px dashed var(--border-color, #444)',
              background: 'var(--bg-secondary, #1a1a1a)',
              fontSize: 13,
            }}>
              <div style={{ fontSize: 11, opacity: 0.6, marginBottom: 4 }}>BTW · {e.question}</div>
              <div style={{ whiteSpace: 'pre-wrap' }}>{e.answer}{e.isStreaming && '▌'}</div>
            </div>
          ))}
        </div>
      </div>
      {!isAtBottom && (
        <button
          className="scroll-to-bottom-btn"
          onClick={() => {
            cancelPrependPreservation();
            scrollToBottom('auto');
          }}
          title="Scroll to latest"
        >
          <ChevronDownIcon size={18} />
        </button>
      )}
    </div>
  );
});
