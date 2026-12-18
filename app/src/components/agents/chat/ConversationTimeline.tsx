import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import type {
  AgentConversationApprovalRequired,
  AgentConversationPendingMessage,
  AgentDef,
  AgentMessageEvent,
  QueuedRunView,
  RunOutcome,
} from "../../../features/agents/types";
import { useAutoScroll } from "../../../hooks/useAutoScroll";
import {
  entriesThroughAnchor,
  PrependScrollAnchor,
} from "../../layout/prependScrollAnchor";
import {
  AgentTurnFrame,
  ChannelEntryCard,
  ConversationUserRow,
  PeerMessageCard,
  ReplyReceipt,
} from "../AgentConversationCards";
import { AgentMonogram, ChannelMark } from "../AgentAvatar";
import { shortModelLabel } from "../agentIdentity";
import {
  agentSpeechKey,
  createSpeechGroupCursor,
  liveTurnEntry,
  messageMetadata,
  overlayHidesTimelineTurn,
  speechSpeakerKey,
  type ConversationRenderItem,
  type LiveConversationTurn,
  type PlacedOutboundReplies,
} from "../conversationTurns";
import { ApprovalCard } from "./ApprovalCard";

type AgentMessageReceivedEvent = Extract<AgentMessageEvent, { event_type: "message_received" }>;
type AgentMessageSentEvent = Extract<AgentMessageEvent, { event_type: "message_sent" }>;

export interface ConversationTimelineProps {
  conversationKey: string;
  loading: boolean;
  isStreaming: boolean;
  hasHistory: boolean;
  agentName: string;
  agentColor?: string;
  agentDescription?: string;
  agentModel?: string;
  agentToolsCount?: number;
  agentMemoryEnabled?: boolean;
  channelInstructions?: string;
  channelMembers?: AgentDef[];
  headerTitle: string;
  memberCount: number;
  conversationItems: ConversationRenderItem[];
  liveTurn: LiveConversationTurn | null;
  parallelLiveTurns?: LiveConversationTurn[];
  activeRunId?: string;
  agentsById: Map<string, AgentDef>;
  agentsByName: Map<string, AgentDef>;
  trailingUserKey: string | null;
  showPendingUser: boolean;
  pendingUserMessage: string | null;
  extraPendingMessages: AgentConversationPendingMessage[];
  waitLabel: string | null;
  placedReplies: PlacedOutboundReplies<AgentMessageSentEvent>;
  historyLeftoverReceipts: AgentMessageSentEvent[];
  liveReplyReceipts: AgentMessageSentEvent[];
  visibleFinishedLiveTurns: LiveConversationTurn[];
  pendingInboundEvents: AgentMessageReceivedEvent[];
  pendingApprovals: AgentConversationApprovalRequired[];
  resolvingApprovals: Record<string, string>;
  passFold: { count: number; names: string[] } | null;
  runOutcome?: RunOutcome | null;
  queuedRuns: QueuedRunView[];
  waitReason?: string | null;
  deliveryStatus: (messageId?: string, completedLabel?: string) => string | null;
  onSetInput: (val: string) => void;
  onRespondApproval: (
    approval: AgentConversationApprovalRequired,
    choice: string,
    options?: { feedback?: string; usePrefix?: boolean },
  ) => void;
  onRetryInterrupted: () => void;
  onMarkRead?: (sequence: number) => void;
  maxEntrySequence?: number;
}

const EMPTY_RECEIPTS: AgentMessageSentEvent[] = [];
const EMPTY_MEMBERS: AgentDef[] = [];
const EMPTY_LIVE_TURNS: LiveConversationTurn[] = [];
const EMPTY_FORCE_MOUNT = new Set<string>();

/** Keep initial render fast for long channels; older turns load progressively on scroll-up. */
const INITIAL_VISIBLE_ITEMS = 30;
const LOAD_OLDER_STEP = 30;
const PREPEND_TRIGGER_PX = 400;
const SCROLL_IDLE_FALLBACK_MS = 120;
/**
 * Keep the newest tail items outside CSS `content-visibility: auto` deferral
 * so above-the-fold turns at the bottom viewport never delay first paint or shift.
 */
const INITIAL_VIEWPORT_TAIL_COUNT = 10;

export const ConversationTimeline = memo(function ConversationTimeline({
  conversationKey,
  loading,
  isStreaming,
  hasHistory,
  agentName,
  agentColor,
  agentDescription,
  agentModel,
  agentToolsCount = 0,
  agentMemoryEnabled = false,
  channelInstructions,
  channelMembers = EMPTY_MEMBERS,
  headerTitle,
  memberCount,
  conversationItems,
  liveTurn,
  parallelLiveTurns = EMPTY_LIVE_TURNS,
  activeRunId,
  agentsById,
  agentsByName,
  trailingUserKey,
  showPendingUser,
  pendingUserMessage,
  extraPendingMessages,
  waitLabel,
  placedReplies,
  historyLeftoverReceipts,
  liveReplyReceipts,
  visibleFinishedLiveTurns,
  pendingInboundEvents,
  pendingApprovals,
  resolvingApprovals,
  passFold,
  runOutcome,
  queuedRuns,
  waitReason,
  deliveryStatus,
  onSetInput,
  onRespondApproval,
  onRetryInterrupted,
  onMarkRead,
  maxEntrySequence,
}: ConversationTimelineProps) {
  const [visibleCount, setVisibleCount] = useState(INITIAL_VISIBLE_ITEMS);
  const [isLoadingOlder, setIsLoadingOlder] = useState(false);
  const isLoadingOlderRef = useRef(false);
  isLoadingOlderRef.current = isLoadingOlder;

  const prependAnchorRef = useRef(new PrependScrollAnchor());
  const settleFramesRef = useRef<number[]>([]);
  const pendingPrependRef = useRef(false);
  const scrollIdleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const lastMarkedSeqRef = useRef<number>(-1);
  const onMarkReadRef = useRef(onMarkRead);
  onMarkReadRef.current = onMarkRead;
  const maxEntrySequenceRef = useRef(maxEntrySequence);
  maxEntrySequenceRef.current = maxEntrySequence;

  const hiddenCount = Math.max(0, conversationItems.length - visibleCount);
  const hasMoreHistory = hiddenCount > 0;

  const visibleItems = useMemo(
    () => (hiddenCount > 0 ? conversationItems.slice(hiddenCount) : conversationItems),
    [conversationItems, hiddenCount],
  );

  const visibleKeys = useMemo(
    () => visibleItems.map((item) => item.key),
    [visibleItems],
  );

  const liveTurnId = liveTurn?.turnId ?? null;
  const liveTurnFinished = Boolean(liveTurn?.endTime);

  // Reuse the battle-tested ChatArea stick-to-bottom hook: pre-paint layout pins,
  // ResizeObserver reflow pinning, overshoot correction, and wheel/touch escape.
  // Pass only structural identity (never the mutable `liveTurn` object) so
  // 60Hz streaming frames never tear down ResizeObserver or scroll listeners.
  const { scrollRef, contentRef, scrollToBottom, isAtBottom } = useAutoScroll<
    HTMLDivElement,
    HTMLDivElement
  >({
    deps: [
      conversationKey,
      loading,
      visibleItems.length,
      liveTurnId,
      liveTurnFinished,
      parallelLiveTurns.length,
      visibleFinishedLiveTurns.length,
      pendingUserMessage,
      extraPendingMessages.length,
      pendingApprovals.length,
      queuedRuns.length,
    ],
    isProcessing: isStreaming,
  });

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

  const cancelPrependPreservation = useCallback(() => {
    if (!prependAnchorRef.current.isActive() && !isLoadingOlderRef.current) return;
    prependAnchorRef.current.cancel();
    cancelSettleFrames();
    setIsLoadingOlder(false);
  }, [cancelSettleFrames]);

  const restoreAnchor = useCallback(() => {
    const scrollEl = scrollRef.current;
    if (!scrollEl) return;
    prependAnchorRef.current.restore(scrollEl);
  }, [scrollRef]);

  // Reset pagination, anchor state, and read cursor whenever the conversation changes.
  useEffect(() => {
    setVisibleCount(INITIAL_VISIBLE_ITEMS);
    lastMarkedSeqRef.current = -1;
    prependAnchorRef.current.cancel();
    cancelPendingPrepend();
    cancelSettleFrames();
    setIsLoadingOlder(false);
  }, [conversationKey, cancelPendingPrepend, cancelSettleFrames]);

  useEffect(() => {
    if (maxEntrySequence == null || maxEntrySequence < lastMarkedSeqRef.current) {
      lastMarkedSeqRef.current = -1;
    }
  }, [maxEntrySequence]);

  // Always land cleanly at the bottom on initial open, channel switch, or reload completion.
  const prevConversationKeyRef = useRef<string>(conversationKey);
  const prevLoadingRef = useRef<boolean>(loading);
  useLayoutEffect(() => {
    const switched = prevConversationKeyRef.current !== conversationKey;
    const finishedLoading = prevLoadingRef.current && !loading;
    prevConversationKeyRef.current = conversationKey;
    prevLoadingRef.current = loading;
    if ((switched || finishedLoading) && !loading) {
      scrollToBottom("auto");
    }
  }, [conversationKey, loading, scrollToBottom]);

  // Snap to bottom when the user sends a message or a new tool approval arrives.
  const prevPendingUserRef = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (pendingUserMessage && pendingUserMessage !== prevPendingUserRef.current) {
      cancelPrependPreservation();
      scrollToBottom("auto");
    }
    prevPendingUserRef.current = pendingUserMessage;
  }, [pendingUserMessage, cancelPrependPreservation, scrollToBottom]);

  const prevApprovalsCountRef = useRef(0);
  useEffect(() => {
    if (pendingApprovals.length > prevApprovalsCountRef.current) {
      cancelPrependPreservation();
      scrollToBottom("auto");
    }
    prevApprovalsCountRef.current = pendingApprovals.length;
  }, [pendingApprovals.length, cancelPrependPreservation, scrollToBottom]);

  // Restore exact viewport position before paint after prepending older items.
  useLayoutEffect(() => {
    if (!prependAnchorRef.current.isActive()) return;
    restoreAnchor();
    if (!isLoadingOlder) return;
    cancelSettleFrames();
    const first = requestAnimationFrame(() => {
      restoreAnchor();
      const second = requestAnimationFrame(() => {
        restoreAnchor();
        settleFramesRef.current = [];
        prependAnchorRef.current.cancel();
        setIsLoadingOlder(false);
      });
      settleFramesRef.current = [second];
    });
    settleFramesRef.current = [first];
  }, [visibleItems.length, isLoadingOlder, restoreAnchor, cancelSettleFrames]);

  // Hold viewport steady if prepended code/markdown/tool blocks resize asynchronously.
  useEffect(() => {
    if (!isLoadingOlder) return;
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (prependAnchorRef.current.isActive()) {
        restoreAnchor();
      }
    });
    ro.observe(content);
    return () => ro.disconnect();
  }, [contentRef, isLoadingOlder, restoreAnchor]);

  useEffect(() => () => {
    cancelSettleFrames();
    cancelPendingPrepend();
  }, [cancelPendingPrepend, cancelSettleFrames]);

  useEffect(() => {
    if (isStreaming) {
      cancelPendingPrepend();
      cancelPrependPreservation();
    }
  }, [cancelPendingPrepend, cancelPrependPreservation, isStreaming]);

  const forceMountIds = useMemo(
    () =>
      isLoadingOlder
        ? entriesThroughAnchor(visibleKeys, prependAnchorRef.current.anchorId())
        : EMPTY_FORCE_MOUNT,
    [isLoadingOlder, visibleKeys],
  );

  const loadOlderNow = useCallback(() => {
    const scrollEl = scrollRef.current;
    if (!scrollEl || !hasMoreHistory || isLoadingOlderRef.current || visibleKeys.length === 0) {
      return;
    }
    cancelPendingPrepend();
    const anchorKey = visibleKeys[0];
    if (!prependAnchorRef.current.capture(scrollEl, anchorKey)) {
      setVisibleCount((count) => count + LOAD_OLDER_STEP);
      return;
    }
    cancelSettleFrames();
    setIsLoadingOlder(true);
    setVisibleCount((count) => count + LOAD_OLDER_STEP);
  }, [cancelPendingPrepend, cancelSettleFrames, hasMoreHistory, scrollRef, visibleKeys]);

  const prependStateRef = useRef({
    hasMoreHistory,
    isStreaming,
    loading,
    visibleKeys,
    isAtBottom,
  });
  prependStateRef.current = {
    hasMoreHistory,
    isStreaming,
    loading,
    visibleKeys,
    isAtBottom,
  };

  const canAutoPrepend = useCallback((target: HTMLDivElement) => {
    const s = prependStateRef.current;
    return (
      s.hasMoreHistory &&
      !isLoadingOlderRef.current &&
      !s.isStreaming &&
      !s.loading &&
      s.visibleKeys.length > 0 &&
      target.scrollTop <= PREPEND_TRIGGER_PX
    );
  }, []);

  const commitPendingPrepend = useCallback(() => {
    if (!pendingPrependRef.current) return;
    const target = scrollRef.current;
    cancelPendingPrepend();
    if (!target || !canAutoPrepend(target)) return;
    loadOlderNowRef.current();
  }, [canAutoPrepend, cancelPendingPrepend, scrollRef]);

  const loadOlderNowRef = useRef(loadOlderNow);
  loadOlderNowRef.current = loadOlderNow;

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
    const onScrollEnd = () => commitPendingPrepend();
    target.addEventListener("scrollend", onScrollEnd);
    return () => {
      target.removeEventListener("scrollend", onScrollEnd);
      cancelPendingPrepend();
    };
  }, [cancelPendingPrepend, commitPendingPrepend, scrollRef]);

  const handleScroll = useCallback(
    (event: React.UIEvent<HTMLDivElement>) => {
      if (!prependStateRef.current.hasMoreHistory && !pendingPrependRef.current) return;
      const target = event.currentTarget;
      if (!canAutoPrepend(target)) {
        if (pendingPrependRef.current) cancelPendingPrepend();
        return;
      }
      schedulePendingPrepend();
    },
    [canAutoPrepend, cancelPendingPrepend, schedulePendingPrepend],
  );

  const handleMovingScrollIntent = useCallback(() => {
    if (prependAnchorRef.current.isActive() || isLoadingOlderRef.current) {
      cancelPrependPreservation();
    }
    if (!prependStateRef.current.hasMoreHistory) {
      if (pendingPrependRef.current) cancelPendingPrepend();
      return;
    }
    const target = scrollRef.current;
    if (target && canAutoPrepend(target)) {
      schedulePendingPrepend();
    } else if (pendingPrependRef.current) {
      cancelPendingPrepend();
    }
  }, [
    canAutoPrepend,
    cancelPendingPrepend,
    cancelPrependPreservation,
    schedulePendingPrepend,
    scrollRef,
  ]);

  // Passive wheel/touch listeners keep 120Hz trackpad scrolling on the compositor thread.
  useEffect(() => {
    const target = scrollRef.current;
    if (!target) return;
    target.addEventListener("wheel", handleMovingScrollIntent, { passive: true });
    target.addEventListener("touchmove", handleMovingScrollIntent, { passive: true });
    return () => {
      target.removeEventListener("wheel", handleMovingScrollIntent);
      target.removeEventListener("touchmove", handleMovingScrollIntent);
    };
  }, [handleMovingScrollIntent, scrollRef]);

  const handlePointerDown = useCallback(() => {
    if (pendingPrependRef.current) cancelPendingPrepend();
    cancelPrependPreservation();
  }, [cancelPendingPrepend, cancelPrependPreservation]);

  // Mark channel read whenever the user is docked at the bottom and the window is focused.
  const flushMarkRead = useCallback(() => {
    const { isAtBottom: atBottom, loading: isLoading } = prependStateRef.current;
    const seq = maxEntrySequenceRef.current;
    const markRead = onMarkReadRef.current;
    if (
      atBottom &&
      !isLoading &&
      markRead &&
      seq != null &&
      seq > lastMarkedSeqRef.current &&
      (typeof document === "undefined" || document.hasFocus())
    ) {
      lastMarkedSeqRef.current = seq;
      markRead(seq);
    }
  }, []);

  useEffect(() => {
    flushMarkRead();
  }, [flushMarkRead, isAtBottom, loading, maxEntrySequence]);

  useEffect(() => {
    window.addEventListener("focus", flushMarkRead);
    return () => window.removeEventListener("focus", flushMarkRead);
  }, [flushMarkRead]);

  const showSpeakerIdentity = useMemo(() => {
    if (memberCount > 1) return true;
    const speakers = new Set<string>();
    for (const item of conversationItems) {
      if (item.type === "turn" && item.agentId) speakers.add(item.agentId);
    }
    for (const turn of visibleFinishedLiveTurns) {
      if (turn.agentId) speakers.add(turn.agentId);
    }
    for (const turn of parallelLiveTurns) {
      if (turn.agentId) speakers.add(turn.agentId);
    }
    if (liveTurn?.agentId) speakers.add(liveTurn.agentId);
    return speakers.size > 1;
  }, [memberCount, conversationItems, visibleFinishedLiveTurns, parallelLiveTurns, liveTurn]);

  const takeSpeechGroup = createSpeechGroupCursor();
  const speakerName = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.name) || agentName;
  const speakerColor = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.color) || agentColor;

  const showLiveTurn = liveTurn != null;

  return (
    <div className="agent-conversation-timeline-wrap">
      <div
        className="agent-conversation-history"
        ref={scrollRef}
        onScroll={handleScroll}
        onPointerDown={handlePointerDown}
      >
        <div ref={contentRef} className="agent-conversation-history-content">
          {loading && !hasHistory && (
            <div className="agent-conversation-state">
              <LoaderIcon className="animate-spin" size={18} /> Opening {agentName}…
            </div>
          )}

          {!loading && !hasHistory && extraPendingMessages.length === 0 && !pendingUserMessage && (
            <div className="agent-conversation-empty">
              <div className="agent-empty-intro">
                {memberCount > 1 ? (
                  <ChannelMark size="lg" />
                ) : (
                  <AgentMonogram name={agentName} color={agentColor} size="lg" />
                )}
                <div className="agent-empty-copy">
                  <h2>{memberCount > 1 ? headerTitle : agentName}</h2>
                  <p>
                    {memberCount > 1
                      ? channelInstructions?.trim() ||
                        "Shared room for the team. Lead responds by default and delegates to specialists when needed, or mention @name / @all directly."
                      : agentDescription?.trim() ||
                        "Direct conversation. Use @ in the composer at any time to bring another agent in."}
                  </p>
                </div>
              </div>

              <div className="agent-empty-meta">
                {memberCount > 1 ? (
                  channelMembers.map((member) => (
                    <span className="agent-empty-member" key={member.id}>
                      <AgentMonogram name={member.name} color={member.color} size="xs" />
                      <span>{member.name}</span>
                    </span>
                  ))
                ) : (
                  <>
                    <span className="agent-empty-spec-model">
                      {shortModelLabel(agentModel)}
                    </span>
                    <span className="agent-empty-sep" aria-hidden="true">·</span>
                    <span className="agent-empty-spec-item">
                      {agentToolsCount > 0 ? `${agentToolsCount} tools` : "All tools"}
                    </span>
                    {agentMemoryEnabled && (
                      <>
                        <span className="agent-empty-sep" aria-hidden="true">·</span>
                        <span className="agent-empty-spec-item agent-empty-spec-status">
                          <span className="agent-empty-status-dot" aria-hidden="true" />
                          <span>Memory on</span>
                        </span>
                      </>
                    )}
                  </>
                )}
              </div>

              <div className="agent-starter-grid">
                {memberCount > 1 ? (
                  <>
                    <button
                      type="button"
                      onClick={() =>
                        onSetInput("Split the current task across the team, note key decisions on the board, and get started.")
                      }
                    >
                      <span className="agent-starter-copy">
                        <span className="agent-starter-title">Coordinate &amp; divide work</span>
                        <span className="agent-starter-hint">Assign roles, update the room board, and begin</span>
                      </span>
                      <span className="agent-starter-arrow" aria-hidden="true">↗</span>
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        onSetInput("Review our current approach together and call out any risks or blind spots.")
                      }
                    >
                      <span className="agent-starter-copy">
                        <span className="agent-starter-title">Review &amp; critique</span>
                        <span className="agent-starter-hint">Get independent perspectives from each member</span>
                      </span>
                      <span className="agent-starter-arrow" aria-hidden="true">↗</span>
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      onClick={() =>
                        onSetInput("Inspect the current task and highlight the key issues or next steps.")
                      }
                    >
                      <span className="agent-starter-copy">
                        <span className="agent-starter-title">Inspect &amp; diagnose</span>
                        <span className="agent-starter-hint">Check current context and surface key findings</span>
                      </span>
                      <span className="agent-starter-arrow" aria-hidden="true">↗</span>
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        onSetInput("Break down the goal into concrete steps with risks and verification.")
                      }
                    >
                      <span className="agent-starter-copy">
                        <span className="agent-starter-title">Draft an execution plan</span>
                        <span className="agent-starter-hint">Outline ordered steps before making changes</span>
                      </span>
                      <span className="agent-starter-arrow" aria-hidden="true">↗</span>
                    </button>
                  </>
                )}
              </div>
            </div>
          )}

          {hasMoreHistory && (
            <div className="agent-load-earlier-row">
              <button
                type="button"
                className="agent-load-earlier-btn"
                onClick={loadOlderNow}
                disabled={isLoadingOlder}
              >
                {isLoadingOlder ? (
                  <>
                    <LoaderIcon className="animate-spin" size={12} aria-hidden="true" />
                    <span>Loading earlier messages…</span>
                  </>
                ) : (
                  <span>Show earlier messages ({hiddenCount} more)</span>
                )}
              </button>
            </div>
          )}

          {visibleItems.map((item, itemIndex) => {
            if (overlayHidesTimelineTurn(item, liveTurn, activeRunId)) {
              return null;
            }
            const isDeferredHistorical =
              !forceMountIds.has(item.key) &&
              itemIndex < visibleItems.length - INITIAL_VIEWPORT_TAIL_COUNT;
            const isGroupStart = takeSpeechGroup(speechSpeakerKey(item));
            if (item.type === "peer") {
              const metadata = messageMetadata(item.message);
              const status = deliveryStatus(metadata?.message_id, "Processed");
              const sender = metadata?.from_agent_id
                ? agentsById.get(metadata.from_agent_id)
                : metadata?.from_display_name
                  ? agentsByName.get(metadata.from_display_name)
                  : undefined;
              return (
                <div
                  key={item.key}
                  data-entry-id={item.key}
                  className={isDeferredHistorical ? "agent-turn-deferred" : undefined}
                >
                  <PeerMessageCard
                    senderName={metadata?.from_display_name || sender?.name || "Agent"}
                    senderColor={sender?.color}
                    content={metadata?.display_content || item.message.content}
                    kind={metadata?.direction === "inbound_reply" ? "reply" : "message"}
                    priority={Boolean(metadata?.priority)}
                    status={status}
                  />
                </div>
              );
            }
            if (item.type === "user") {
              const metadata = messageMetadata(item.message);
              const status =
                metadata?.direction === "outbound_request"
                  ? deliveryStatus(metadata.message_id, "Replied")
                  : null;
              const waitingHere =
                item.key === trailingUserKey &&
                !showPendingUser &&
                extraPendingMessages.length === 0 &&
                !showLiveTurn &&
                Boolean(waitLabel);
              return (
                <ConversationUserRow
                  key={item.key}
                  entryId={item.key}
                  content={item.message.content ?? ""}
                  isGroupStart={isGroupStart}
                  outboundTarget={
                    metadata?.direction === "outbound_request"
                      ? metadata.to_display_name || "agent"
                      : undefined
                  }
                  outboundPriority={Boolean(metadata?.priority)}
                  deliveryStatus={status}
                  waitLabel={waitingHere ? waitLabel : null}
                />
              );
            }
            if (item.type === "system") {
              return (
                <div className="agent-channel-system" data-entry-id={item.key} key={item.key}>
                  {item.text}
                </div>
              );
            }
            if (item.type === "card") {
              return (
                <div key={item.key} data-entry-id={item.key}>
                  <ChannelEntryCard
                    kind={item.kind}
                    title={item.title}
                    body={item.body}
                  />
                </div>
              );
            }
            const receipts = placedReplies.byTurnKey.get(item.key) ?? EMPTY_RECEIPTS;
            return (
              <div
                key={item.key}
                data-entry-id={item.key}
                className={`agent-turn-with-receipts${isDeferredHistorical ? " agent-turn-deferred" : ""}`}
                data-group-start={isGroupStart || undefined}
              >
                <AgentTurnFrame
                  name={speakerName(item.agentId)}
                  working={false}
                  color={speakerColor(item.agentId)}
                  error={item.error}
                  entry={item.entry}
                  isGroupStart={isGroupStart}
                  showSpeakerIdentity={showSpeakerIdentity}
                />
                {receipts.map((event) => (
                  <ReplyReceipt
                    key={`reply-${event.message_id ?? event.payload.to}`}
                    fromName={agentName}
                    toName={event.payload.to}
                    status={deliveryStatus(event.message_id, "Delivered")}
                  />
                ))}
              </div>
            );
          })}

          {historyLeftoverReceipts.map((event) => (
            <ReplyReceipt
              key={`reply-leftover-${event.message_id ?? event.payload.to}`}
              fromName={agentName}
              toName={event.payload.to}
              status={deliveryStatus(event.message_id, "Delivered")}
            />
          ))}

          {showPendingUser && pendingUserMessage && (
            <ConversationUserRow
              content={pendingUserMessage}
              isGroupStart={takeSpeechGroup("user")}
              pending
              testId="pending-user-message"
              waitLabel={waitLabel || "Waiting for agent"}
            />
          )}

          {extraPendingMessages.map((message) => (
            <ConversationUserRow
              key={message.turn_id}
              content={message.content}
              isGroupStart={takeSpeechGroup("user")}
              pending
              testId="pending-user-message"
              waitLabel={waitLabel || "Waiting for agent"}
            />
          ))}

          {pendingInboundEvents.map((event) => {
            const status = deliveryStatus(event.message_id, "Processed");
            const sender = event.payload.from ? agentsByName.get(event.payload.from) : undefined;
            takeSpeechGroup(`peer:${sender?.id || event.payload.from || "unknown"}`);
            return (
              <PeerMessageCard
                key={`pending-${event.message_id}`}
                senderName={event.payload.from || "Agent"}
                senderColor={sender?.color}
                content={event.payload.display_content || "Message received"}
                kind={event.payload.kind === "reply" ? "reply" : "message"}
                priority={Boolean(event.payload.priority)}
                status={status || "Waiting for agent"}
                pending
              />
            );
          })}

          {visibleFinishedLiveTurns.map((turn) => {
            const isGroupStart = takeSpeechGroup(agentSpeechKey(turn.agentId));
            return (
              <div
                key={`finished-${turn.turnId}`}
                className="agent-turn-with-receipts"
                data-group-start={isGroupStart || undefined}
              >
                <AgentTurnFrame
                  name={speakerName(turn.agentId)}
                  working={false}
                  color={speakerColor(turn.agentId)}
                  entry={liveTurnEntry(turn)}
                  isGroupStart={isGroupStart}
                  showSpeakerIdentity={showSpeakerIdentity}
                />
              </div>
            );
          })}

          {parallelLiveTurns.map((turn) => {
            const isGroupStart = takeSpeechGroup(agentSpeechKey(turn.agentId));
            return (
              <div
                key={`parallel-${turn.turnId}`}
                className="agent-turn-with-receipts"
                data-group-start={isGroupStart || undefined}
              >
                <AgentTurnFrame
                  name={speakerName(turn.agentId)}
                  working={!turn.endTime}
                  color={speakerColor(turn.agentId)}
                  entry={liveTurnEntry(turn)}
                  isGroupStart={isGroupStart}
                  showSpeakerIdentity={showSpeakerIdentity}
                />
              </div>
            );
          })}

          {showLiveTurn && liveTurn && (() => {
            const isGroupStart = takeSpeechGroup(agentSpeechKey(liveTurn.agentId));
            return (
              <div className="agent-turn-with-receipts" data-group-start={isGroupStart || undefined}>
                <AgentTurnFrame
                  name={speakerName(liveTurn.agentId)}
                  working={!liveTurn.endTime}
                  color={speakerColor(liveTurn.agentId)}
                  entry={liveTurnEntry(liveTurn)}
                  isGroupStart={isGroupStart}
                  showSpeakerIdentity={showSpeakerIdentity}
                />
                {liveReplyReceipts.map((event) => (
                  <ReplyReceipt
                    key={`reply-live-${event.message_id ?? event.payload.to}`}
                    fromName={agentName}
                    toName={event.payload.to}
                    status={deliveryStatus(event.message_id, "Delivered")}
                  />
                ))}
              </div>
            );
          })()}

          {pendingApprovals.map((approval) => (
            <ApprovalCard
              key={`${approval.turn_id}:${approval.prompt_id}`}
              approval={approval}
              resolvingChoice={resolvingApprovals[`${approval.turn_id}:${approval.prompt_id}`]}
              agentName={agentName}
              onRespond={onRespondApproval}
            />
          ))}

          {passFold && (
            <div className="agent-channel-system">{passFold.count} passed</div>
          )}

          {runOutcome && (runOutcome.successful_post_ids.length > 0 || runOutcome.failed_agents.length > 0) && (
            <div className="agent-channel-system">
              {runOutcome.successful_post_ids.length} replies
              {runOutcome.passed_agents.length ? ` · ${runOutcome.passed_agents.length} passed` : ""}
              {runOutcome.failed_agents.length ? ` · ${runOutcome.failed_agents.length} failed` : ""}
            </div>
          )}

          {queuedRuns.map((queued) => (
            <div className="agent-channel-system" key={queued.run_id}>
              Queued #{queued.queue_position + 1}
              {queued.speaker_plan_snapshot?.agent_ids?.length
                ? ` · ${queued.speaker_plan_snapshot.agent_ids.length} speakers`
                : ""}
            </div>
          ))}

          {waitReason === "run_failed" && (
            <div className="agent-channel-system">
              <button type="button" className="agent-retry-turn" onClick={onRetryInterrupted}>
                Retry interrupted turn
              </button>
            </div>
          )}
        </div>
      </div>

      {!isAtBottom && hasHistory && !loading && (
        <button
          type="button"
          className="scroll-to-bottom-btn"
          onClick={() => {
            cancelPrependPreservation();
            scrollToBottom("auto");
          }}
          title="Scroll to latest"
          aria-label="Scroll to latest"
        >
          <ChevronDownIcon size={18} />
        </button>
      )}
    </div>
  );
});
