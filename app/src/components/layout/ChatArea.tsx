import {
  type MutableRefObject,
  type RefObject,
  useState,
  memo,
  useRef,
  useLayoutEffect,
  useEffect,
  useCallback,
  useMemo,
} from 'react';
import { useSelector, shallowEqual } from 'react-redux';
import { RootState } from '../../store';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import { LazyEntry } from '../chat/LazyEntry';
import { loadMorePrompts, selectActiveBtwEntries } from '../../features/chat/chatSlice';
import { fetchOlderPrompts } from '../../features/project/projectSlice';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useAutoScroll } from '../../hooks/useAutoScroll';
import {
  entriesThroughAnchor,
  PrependScrollAnchor,
} from './prependScrollAnchor';

const PREPEND_PREPARE_THRESHOLD_PX = 800;
const SCROLL_IDLE_FALLBACK_MS = 120;
const EMPTY_FORCE_MOUNT = new Set<string>();

const BTW_CARD_STYLE: React.CSSProperties = {
  alignSelf: 'center',
  maxWidth: '80%',
  padding: '8px 12px',
  borderRadius: 8,
  border: '1px dashed var(--border-color, #444)',
  background: 'var(--bg-secondary, #1a1a1a)',
  fontSize: 13,
};
const BTW_QUESTION_STYLE: React.CSSProperties = { fontSize: 11, opacity: 0.6, marginBottom: 4 };
const BTW_ANSWER_STYLE: React.CSSProperties = { whiteSpace: 'pre-wrap' };

/** Isolated /btw streaming list so side-channel deltas never re-render ChatArea or LazyEntry. */
const BtwEntriesList = memo(function BtwEntriesList() {
  const btwEntries = useSelector(selectActiveBtwEntries, shallowEqual);
  if (btwEntries.length === 0) return null;
  return (
    <>
      {btwEntries.map((e) => (
        <div key={e.id} style={BTW_CARD_STYLE}>
          <div style={BTW_QUESTION_STYLE}>BTW · {e.question}</div>
          <div style={BTW_ANSWER_STYLE}>
            {e.answer}
            {e.isStreaming && '▌'}
          </div>
        </div>
      ))}
    </>
  );
});

interface ChatAreaProps {
  entryIds: string[];
  defaultModel: string;
  isProcessing: boolean;
  scrollToBottomRef?: MutableRefObject<((behavior?: ScrollBehavior) => void) | null>;
  /** Optional external refs (used by tests to inspect DOM scroll behavior directly). */
  scrollRef?: RefObject<HTMLDivElement | null>;
  contentRef?: RefObject<HTMLDivElement | null>;
  handleRetry: (id: string, text?: string) => void;
  onSend: (msg: string | { text: string }) => void;
}

export const ChatArea = memo(function ChatArea({
  entryIds,
  defaultModel,
  isProcessing,
  scrollToBottomRef,
  scrollRef: externalScrollRef,
  contentRef: externalContentRef,
  handleRetry,
  onSend,
}: ChatAreaProps) {
  const dispatch = useAppDispatch();
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const allPromptsLength = useSelector(
    (state: RootState) => state.chat.allPrompts[activeSessionId ?? '']?.length ?? 0,
  );
  const visiblePromptsCount = useSelector(
    (state: RootState) => state.chat.visiblePromptsCount[activeSessionId ?? ''] ?? 0,
  );
  const hasMoreRemote = useSelector((state: RootState) =>
    Boolean(state.chat.hasMorePrompts?.[activeSessionId ?? '']),
  );
  const oldestTurnIndex = useSelector(
    (state: RootState) => state.chat.oldestTurnIndex?.[activeSessionId ?? ''] ?? null,
  );
  const loadingOlderRemote = useSelector((state: RootState) =>
    Boolean(state.chat.loadingOlderPrompts?.[activeSessionId ?? '']),
  );

  const { scrollRef, contentRef, scrollToBottom, isAtBottom } = useAutoScroll<
    HTMLDivElement,
    HTMLDivElement
  >({
    deps: [entryIds.length, activeSessionId],
    isProcessing,
    resetKey: activeSessionId,
    scrollRef: externalScrollRef,
    contentRef: externalContentRef,
  });

  useEffect(() => {
    if (!scrollToBottomRef) return;
    scrollToBottomRef.current = scrollToBottom;
    return () => {
      if (scrollToBottomRef.current === scrollToBottom) {
        scrollToBottomRef.current = null;
      }
    };
  }, [scrollToBottomRef, scrollToBottom]);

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
    if (!isLoadingOlderRef.current || pendingReadyEntriesRef.current?.size !== 0) return;
    finishInitialPrependLayout();
  }, [finishInitialPrependLayout]);

  const getInitialHeight = useCallback((entryId: string) => {
    return entryHeightLedgerRef.current.get(entryId);
  }, []);

  const handleEntryHeightChange = useCallback((entryId: string, height: number) => {
    entryHeightLedgerRef.current.set(entryId, height);
  }, []);

  const handleEntryReady = useCallback(
    (entryId: string) => {
      const pending = pendingReadyEntriesRef.current;
      if (!pending?.delete(entryId) || pending.size !== 0) return;
      scheduleInitialPrependSettle();
    },
    [scheduleInitialPrependSettle],
  );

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

  // Only observe content resizes while a prepend transaction is active.
  useEffect(() => {
    if (!isLoadingOlder) return;
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (!prependAnchorRef.current.isActive()) return;
      layoutRevisionRef.current += 1;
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
    () =>
      isLoadingOlder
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

  const hasHiddenLocalPrompts = visiblePromptsCount < allPromptsLength;
  const canFetchRemoteOlder = hasMoreRemote && oldestTurnIndex !== null && !loadingOlderRemote;
  const hasMorePrompts = hasHiddenLocalPrompts || canFetchRemoteOlder;

  // Store changing prepend parameters in a ref so native passive DOM listeners
  // (`scrollend`, `wheel`, `touchmove`) attach once and never churn on new entries.
  const prependStateRef = useRef({
    activeSessionId,
    entryIds,
    hasMorePrompts,
    hasHiddenLocalPrompts,
    canFetchRemoteOlder,
    oldestTurnIndex,
    isProcessing,
  });
  prependStateRef.current = {
    activeSessionId,
    entryIds,
    hasMorePrompts,
    hasHiddenLocalPrompts,
    canFetchRemoteOlder,
    oldestTurnIndex,
    isProcessing,
  };

  // Cancel any queued prepend when the underlying prompt pagination state changes
  // so stale scroll-idle timers never fire against outdated list bounds.
  useEffect(() => {
    cancelPendingPrepend();
  }, [
    activeSessionId,
    allPromptsLength,
    visiblePromptsCount,
    hasMoreRemote,
    oldestTurnIndex,
    loadingOlderRemote,
    entryIds.length,
    cancelPendingPrepend,
  ]);

  const canPrepend = useCallback((target: HTMLDivElement) => {
    const s = prependStateRef.current;
    return (
      s.hasMorePrompts &&
      !isLoadingOlderRef.current &&
      !s.isProcessing &&
      Boolean(s.activeSessionId) &&
      s.entryIds.length > 0 &&
      target.scrollTop <= PREPEND_PREPARE_THRESHOLD_PX
    );
  }, []);

  const commitPendingPrepend = useCallback(() => {
    if (!pendingPrependRef.current) return;
    const target = scrollRef.current;
    cancelPendingPrepend();
    const s = prependStateRef.current;
    if (!target || !canPrepend(target) || !s.activeSessionId) return;

    const anchorId = s.entryIds[0];
    if (!prependAnchorRef.current.capture(target, anchorId)) return;
    entriesBeforePrependRef.current = new Set(s.entryIds);
    pendingReadyEntriesRef.current = null;
    cancelSettleFrames();
    setIsLoadingOlder(true);
    if (s.hasHiddenLocalPrompts) {
      dispatch(loadMorePrompts({ sessionId: s.activeSessionId }));
    } else if (s.canFetchRemoteOlder && s.oldestTurnIndex !== null) {
      void dispatch(
        fetchOlderPrompts({
          sessionId: s.activeSessionId,
          beforeTurnIndex: s.oldestTurnIndex,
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
    cancelPendingPrepend,
    cancelPrependPreservation,
    cancelSettleFrames,
    canPrepend,
    dispatch,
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

  const handleScroll = useCallback(
    (e: React.UIEvent<HTMLDivElement>) => {
      if (!prependStateRef.current.hasMorePrompts && !pendingPrependRef.current) return;
      const target = e.currentTarget;
      if (!canPrepend(target)) {
        if (pendingPrependRef.current) cancelPendingPrepend();
        return;
      }
      schedulePendingPrepend();
    },
    [canPrepend, cancelPendingPrepend, schedulePendingPrepend],
  );

  const handleMovingScrollIntent = useCallback(() => {
    if (prependAnchorRef.current.isActive() || isLoadingOlderRef.current) {
      cancelPrependPreservation();
    }
    if (!prependStateRef.current.hasMorePrompts) {
      if (pendingPrependRef.current) cancelPendingPrepend();
      return;
    }
    const target = scrollRef.current;
    if (target && canPrepend(target)) {
      schedulePendingPrepend();
    } else if (pendingPrependRef.current) {
      cancelPendingPrepend();
    }
  }, [
    canPrepend,
    cancelPendingPrepend,
    cancelPrependPreservation,
    schedulePendingPrepend,
    scrollRef,
  ]);

  // Attach native passive scrollend / wheel / touchmove listeners once for the
  // lifetime of the scroll container.
  useEffect(() => {
    const target = scrollRef.current;
    if (!target) return;
    const handleScrollEnd = () => commitPendingPrepend();
    target.addEventListener('scrollend', handleScrollEnd);
    target.addEventListener('wheel', handleMovingScrollIntent, { passive: true });
    target.addEventListener('touchmove', handleMovingScrollIntent, { passive: true });
    return () => {
      target.removeEventListener('scrollend', handleScrollEnd);
      target.removeEventListener('wheel', handleMovingScrollIntent);
      target.removeEventListener('touchmove', handleMovingScrollIntent);
      cancelPendingPrepend();
    };
  }, [cancelPendingPrepend, commitPendingPrepend, handleMovingScrollIntent, scrollRef]);

  const handlePointerDown = useCallback(() => {
    if (pendingPrependRef.current) cancelPendingPrepend();
    cancelPrependPreservation();
  }, [cancelPendingPrepend, cancelPrependPreservation]);

  const handleScrollKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>) => {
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
    },
    [handleMovingScrollIntent],
  );

  const entriesBeforePrepend = entriesBeforePrependRef.current;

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
              scrollRef={scrollRef}
              forceVisible={forceMountIds.has(id) || index >= entryIds.length - 3}
              getInitialHeight={getInitialHeight}
              onHeightChange={handleEntryHeightChange}
              onReady={
                isLoadingOlder && !entriesBeforePrepend?.has(id)
                  ? handleEntryReady
                  : undefined
              }
              onSend={onSend}
            />
          ))}

          <BtwEntriesList />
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
