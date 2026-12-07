import { memo, useEffect, useRef } from "react";
import CheckCircleIcon from "lucide-react/dist/esm/icons/circle-check.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import ZapIcon from "lucide-react/dist/esm/icons/zap.mjs";
import type {
  AgentConversationApprovalRequired,
  AgentConversationPendingMessage,
  AgentDef,
  AgentMessageEvent,
  QueuedRunView,
  RunOutcome,
} from "../../../features/agents/types";
import {
  AgentTurnFrame,
  ChannelEntryCard,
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
  loading: boolean;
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
  onRespondApproval: (approval: AgentConversationApprovalRequired, choice: string) => void;
  onRetryInterrupted: () => void;
  onMarkRead?: (sequence: number) => void;
  maxEntrySequence?: number;
}

const EMPTY_RECEIPTS: AgentMessageSentEvent[] = [];
const EMPTY_MEMBERS: AgentDef[] = [];
const EMPTY_LIVE_TURNS: LiveConversationTurn[] = [];
/** Keep the newest tail turns outside content-visibility deferral so above-the-fold content renders immediately. */
const INITIAL_VIEWPORT_TAIL_COUNT = 4;

export const ConversationTimeline = memo(function ConversationTimeline({
  loading,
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
  const historyRef = useRef<HTMLDivElement>(null);
  const isAtBottomRef = useRef(true);
  const lastMarkedSeqRef = useRef<number>(-1);
  const onMarkReadRef = useRef(onMarkRead);
  onMarkReadRef.current = onMarkRead;
  const maxEntrySequenceRef = useRef(maxEntrySequence);
  maxEntrySequenceRef.current = maxEntrySequence;
  const takeSpeechGroup = createSpeechGroupCursor();

  useEffect(() => {
    if (maxEntrySequence == null || maxEntrySequence < lastMarkedSeqRef.current) {
      lastMarkedSeqRef.current = -1;
    }
  }, [maxEntrySequence, headerTitle]);

  // Coalesce scroll metrics to 1 rAF check per frame and defer mark_channel_read
  // IPC until scrollend (with a debounced fallback where scrollend is unavailable).
  useEffect(() => {
    const node = historyRef.current;
    if (!node) return;
    let rafId: number | null = null;
    let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
    const supportsScrollEnd = 'onscrollend' in window;

    const flushMarkRead = () => {
      const seq = maxEntrySequenceRef.current;
      const markRead = onMarkReadRef.current;
      if (
        isAtBottomRef.current &&
        markRead &&
        seq != null &&
        seq > lastMarkedSeqRef.current &&
        document.hasFocus()
      ) {
        lastMarkedSeqRef.current = seq;
        markRead(seq);
      }
    };

    const evaluateScroll = () => {
      rafId = null;
      isAtBottomRef.current = node.scrollHeight - node.scrollTop - node.clientHeight < 96;
      if (!supportsScrollEnd) {
        if (fallbackTimer !== null) clearTimeout(fallbackTimer);
        fallbackTimer = setTimeout(() => {
          fallbackTimer = null;
          flushMarkRead();
        }, 120);
      }
    };

    const onScroll = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(evaluateScroll);
    };

    const onScrollEnd = () => {
      isAtBottomRef.current = node.scrollHeight - node.scrollTop - node.clientHeight < 96;
      flushMarkRead();
    };

    node.addEventListener('scroll', onScroll, { passive: true });
    if (supportsScrollEnd) {
      node.addEventListener('scrollend', onScrollEnd);
    }
    return () => {
      if (rafId !== null) cancelAnimationFrame(rafId);
      if (fallbackTimer !== null) clearTimeout(fallbackTimer);
      node.removeEventListener('scroll', onScroll);
      if (supportsScrollEnd) {
        node.removeEventListener('scrollend', onScrollEnd);
      }
    };
  }, []);

  // Smart auto-scroll: use instant "auto" scrolling during streaming to avoid
  // smooth-scroll animation fighting on every frame.
  useEffect(() => {
    const node = historyRef.current;
    if (!node) return;
    if (isAtBottomRef.current || pendingUserMessage) {
      node.scrollTo({
        top: node.scrollHeight,
        behavior: liveTurn || parallelLiveTurns.length > 0 ? "auto" : "smooth",
      });
    }
  }, [liveTurn, parallelLiveTurns, pendingUserMessage, extraPendingMessages.length, conversationItems.length]);

  const speakerName = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.name) || agentName;
  const speakerColor = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.color) || agentColor;

  const showLiveTurn = liveTurn != null;

  return (
    <div className="agent-conversation-history" ref={historyRef}>
      {loading && (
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
                    "Shared room for the team. Mention @name to direct a specific agent, or post to let relevant teammates respond."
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
                    <span className="agent-starter-title">Coordinate & divide work</span>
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
                    <span className="agent-starter-title">Review & critique</span>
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
                    <span className="agent-starter-title">Inspect & diagnose</span>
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

      {conversationItems.map((item, itemIndex) => {
        if (overlayHidesTimelineTurn(item, liveTurn, activeRunId)) {
          return null;
        }
        const isDeferredHistorical =
          itemIndex < conversationItems.length - INITIAL_VIEWPORT_TAIL_COUNT;
        const isGroupStart = takeSpeechGroup(speechSpeakerKey(item));
        if (item.type === "peer") {
          const metadata = messageMetadata(item.message);
          const status = deliveryStatus(metadata?.message_id, "Processed");
          const sender = metadata?.from_agent_id ? agentsById.get(metadata.from_agent_id) : undefined;
          return (
            <PeerMessageCard
              key={item.key}
              senderName={metadata?.from_display_name || sender?.name || "Agent"}
              senderColor={sender?.color}
              content={metadata?.display_content || item.message.content}
              kind={metadata?.direction === "inbound_reply" ? "reply" : "message"}
              priority={Boolean(metadata?.priority)}
              status={status}
            />
          );
        }
        if (item.type === "user") {
          const metadata = messageMetadata(item.message);
          const status = metadata?.direction === "outbound_request"
            ? deliveryStatus(metadata.message_id, "Replied")
            : null;
          const waitingHere =
            item.key === trailingUserKey &&
            !showPendingUser &&
            extraPendingMessages.length === 0 &&
            !showLiveTurn &&
            Boolean(waitLabel);
          return (
            <div
              className="agent-conversation-user-group"
              data-group-start={isGroupStart || undefined}
              data-role="user"
              key={item.key}
            >
              <div className="message-row user-row">
                <div className="user-msg">{item.message.content}</div>
              </div>
              {metadata?.direction === "outbound_request" && (
                <div
                  className={`agent-delivery-card${status?.startsWith("Failed") || status?.startsWith("Needs") ? " error" : ""}`}
                >
                  {metadata.priority ? <ZapIcon size={12} /> : <CheckCircleIcon size={12} />}
                  <span>
                    {metadata.priority ? "Priority messaged" : "Messaged"} {metadata.to_display_name}
                  </span>
                  {status && <span>· {status}</span>}
                </div>
              )}
              {waitingHere && (
                <div className="agent-pending-message-status">
                  <LoaderIcon className="animate-spin" size={12} /> {waitLabel}
                </div>
              )}
            </div>
          );
        }
        if (item.type === "system") {
          return (
            <div className="agent-channel-system" key={item.key}>
              {item.text}
            </div>
          );
        }
        if (item.type === "card") {
          return (
            <ChannelEntryCard
              key={item.key}
              kind={item.kind}
              title={item.title}
              body={item.body}
            />
          );
        }
        if (item.type === "pass_fold") {
          return (
            <div className="agent-channel-system" key={item.key}>
              {item.count} passed
            </div>
          );
        }
        const receipts = placedReplies.byTurnKey.get(item.key) ?? EMPTY_RECEIPTS;
        return (
          <div
            key={item.key}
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
        <div
          className="agent-conversation-user-group pending"
          data-group-start={takeSpeechGroup("user") || undefined}
          data-role="user"
          data-testid="pending-user-message"
        >
          <div className="message-row user-row">
            <div className="user-msg">{pendingUserMessage}</div>
          </div>
          <div className="agent-pending-message-status">
            <LoaderIcon className="animate-spin" size={12} /> {waitLabel || "Waiting for agent"}
          </div>
        </div>
      )}

      {extraPendingMessages.map((message) => (
        <div
          className="agent-conversation-user-group pending"
          data-group-start={takeSpeechGroup("user") || undefined}
          data-role="user"
          data-testid="pending-user-message"
          key={message.turn_id}
        >
          <div className="message-row user-row">
            <div className="user-msg">{message.content}</div>
          </div>
          <div className="agent-pending-message-status">
            <LoaderIcon className="animate-spin" size={12} /> {waitLabel || "Waiting for agent"}
          </div>
        </div>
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
  );
});
