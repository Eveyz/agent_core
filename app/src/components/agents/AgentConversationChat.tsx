import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useAppSelector } from "../../hooks/useAppDispatch";
import type {
  AgentConversationApproval,
  AgentConversationApprovalRequired,
  AgentConversationSendResult,
  AgentConversationView,
  AgentDef,
  AgentMessageEvent,
  QueuedRunView,
  RoomBoard,
} from "../../features/agents/types";
import {
  resolveChannelMentions,
  type SelectedAgentMention,
} from "../chat/agentMentions";
import { channelDisplayTitle, channelWaitLabel, channelWorkStatus } from "./channelHelpers";
import {
  createLiveTurn,
  foldPassedTurns,
  applyConcurrentOverlayEvent,
  applyOverlayEvent,
  messageMetadata,
  parkedTurnsStillNeeded,
  groupChannelEntries,
  groupConversationItems,
  placeOutboundReplyReceipts,
  shouldClearLiveTurn,
  splitLiveAndHistoryReceipts,
  trailingUserContent,
  type ChannelEntryCache,
  type ConversationItemCache,
  type LiveConversationTurn,
} from "./conversationTurns";
import { useConfirmDialog } from "../ui/DialogManager";
import { ChannelSettingsModal } from "../ui/ChannelSettingsModal";
import { resolveAgentColor, shortModelLabel } from "./agentIdentity";
import { ConversationHeader } from "./chat/ConversationHeader";
import { RoomBoardBar } from "./chat/RoomBoardBar";
import { ConversationTimeline } from "./chat/ConversationTimeline";
import { AgentTodoDock, extractLatestActiveTodo } from "./chat/AgentTodoDock";
import {
  ConversationComposer,
  type ConversationComposerHandle,
} from "./chat/ConversationComposer";
import "./AgentConversationChat.css";
import { ByteLruCache, utf16Bytes } from "../../utils/byteLruCache";
import { registerMemoryTrimmer } from "../../utils/memoryPressure";

export interface AgentConversationChatProps {
  agent: AgentDef;
  channelId?: string;
  onOpenAgentSettings?: () => void;
}

type AgentTaskEvent = Extract<AgentMessageEvent, { event_type: `task_${string}` }>;
type AgentMessageReceivedEvent = Extract<AgentMessageEvent, { event_type: "message_received" }>;
type AgentMessageSentEvent = Extract<AgentMessageEvent, { event_type: "message_sent" }>;

function isTaskEvent(event: AgentMessageEvent): event is AgentTaskEvent {
  return event.event_type.startsWith("task_");
}

function isMessageReceivedEvent(
  event: AgentMessageEvent,
): event is AgentMessageReceivedEvent {
  return event.event_type === "message_received";
}

function isMessageSentEvent(event: AgentMessageEvent): event is AgentMessageSentEvent {
  return event.event_type === "message_sent";
}

const EMPTY_QUEUED_RUNS: QueuedRunView[] = [];
const EMPTY_REPLY_RECEIPTS: AgentMessageSentEvent[] = [];

// Byte-budgeted in-memory LRU cache (8 MB / 8 views max) so switching between
// recently visited channels/agents renders immediately without unbounded RAM growth.
interface CachedConversationEntry {
  view: AgentConversationView;
  roomBoard: RoomBoard | null;
}

function estimateConversationBytes(entry: CachedConversationEntry): number {
  let bytes = 4096;
  const msgs = entry.view.session?.messages;
  if (msgs) {
    for (let i = 0; i < msgs.length; i++) {
      bytes += 256 + utf16Bytes(msgs[i].content ?? "");
    }
  }
  const entries = entry.view.entries;
  if (entries) {
    for (let i = 0; i < entries.length; i++) {
      const text = entries[i]?.payload?.text;
      bytes += 256 + (typeof text === "string" ? utf16Bytes(text) : 0);
    }
  }
  return bytes;
}

const conversationViewCache = new ByteLruCache<CachedConversationEntry>({
  maxBytes: 8 * 1024 * 1024,
  maxEntries: 8,
  sizeOf: estimateConversationBytes,
});

registerMemoryTrimmer((ratio) => conversationViewCache.trimToRatio(ratio));

function getCachedConversation(cacheKey: string) {
  if (import.meta.env.VITEST) return undefined;
  return conversationViewCache.get(cacheKey);
}

function setCachedConversation(
  cacheKey: string,
  view: AgentConversationView,
  roomBoard: RoomBoard | null,
) {
  if (import.meta.env.VITEST) return;
  conversationViewCache.set(cacheKey, { view, roomBoard });
}

function approvalsSignature(approvals: AgentConversationApprovalRequired[]): string {
  if (approvals.length === 0) return "";
  return approvals.map((a) => `${a.turn_id}:${a.prompt_id}`).join(",");
}

function roomBoardSignature(board: RoomBoard | null): string {
  if (!board) return "";
  return [
    board.goal ?? "",
    board.status ?? "",
    board.updated_by ?? "",
    (board.decisions ?? []).join("\0"),
    (board.open_questions ?? []).join("\0"),
    (board.notes ?? []).join("\0"),
    (board.artifacts ?? []).join("\0"),
  ].join("|");
}

function channelViewSignature(view: AgentConversationView): string {
  const run = view.active_run?.run;
  const turns =
    view.active_run?.turns
      ?.map((turn) => `${turn.id}:${turn.status}:${turn.agent_post_id ?? ""}`)
      .join(",") ?? "";
  const lastEntry = view.entries?.[view.entries.length - 1];
  const lastMessage = view.session.messages[view.session.messages.length - 1];
  const ch = view.channel;
  return [
    view.messaging.next_sequence,
    view.session.messages.length,
    lastMessage?.content?.length ?? 0,
    view.entries?.length ?? 0,
    lastEntry?.id ?? "",
    lastEntry?.updated_at ?? "",
    typeof lastEntry?.payload?.text === "string" ? lastEntry.payload.text.length : 0,
    run?.id ?? "",
    run?.status ?? "",
    run?.current_speaker ?? "",
    turns,
    view.wait_reason ?? "",
    view.queued_runs?.length ?? 0,
    view.pending_messages?.length ?? 0,
    ch?.title ?? "",
    ch?.instructions ?? "",
    ch?.lead_agent_id ?? "",
    ch?.collaboration_mode ?? "",
    ch?.members?.length ?? 0,
    roomBoardSignature(view.room_board ?? null),
  ].join("|");
}

function waitReasonIsWorking(reason?: string | null): boolean {
  return Boolean(
    reason &&
      [
        "waiting_agent",
        "waiting_for_agent",
        "waiting_workspace",
        "waiting_approval",
        "waiting_input",
        "queued_behind_run",
        "queued",
      ].includes(reason),
  );
}

export function AgentConversationChat({
  agent,
  channelId,
  onOpenAgentSettings,
}: AgentConversationChatProps) {
  const agents = useAppSelector((state) => state.agents.agents);
  const activeProjectId = useAppSelector((state) => state.project.activeProjectId);
  const { confirm, dialogElement } = useConfirmDialog();

  const routeCacheKey = channelId
    ? `channel:${channelId}`
    : `agent:${activeProjectId ?? "__adhoc_chat__"}:${agent.id}`;
  const initialCachedRef = useRef<{ key: string; entry: ReturnType<typeof getCachedConversation> } | null>(null);
  if (initialCachedRef.current === null) {
    initialCachedRef.current = {
      key: routeCacheKey,
      entry: getCachedConversation(routeCacheKey),
    };
  }
  const initialCached =
    initialCachedRef.current.key === routeCacheKey ? initialCachedRef.current.entry : undefined;

  const [view, setView] = useState<AgentConversationView | null>(
    () => initialCached?.view ?? null,
  );
  const viewRef = useRef<AgentConversationView | null>(view);
  viewRef.current = view;
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [loading, setLoading] = useState(!initialCached);
  const [sending, setSending] = useState(false);
  const [pendingUserMessage, setPendingUserMessage] = useState<string | null>(null);
  const [pendingApprovals, setPendingApprovals] = useState<AgentConversationApprovalRequired[]>(
    () => initialCached?.view.approvals ?? [],
  );
  const [resolvingApprovals, setResolvingApprovals] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [liveTurn, setLiveTurn] = useState<LiveConversationTurn | null>(null);
  const [finishedLiveTurns, setFinishedLiveTurns] = useState<LiveConversationTurn[]>([]);
  const [parallelLiveTurns, setParallelLiveTurns] = useState<LiveConversationTurn[]>([]);
  const [roomBoard, setRoomBoard] = useState<RoomBoard | null>(
    () => initialCached?.roomBoard ?? initialCached?.view.room_board ?? null,
  );

  const composerRef = useRef<ConversationComposerHandle>(null);
  const conversationIdRef = useRef<string | null>(initialCached?.view.conversation.id ?? null);
  const loadGenerationRef = useRef(0);
  const routeGenerationRef = useRef(0);
  const liveTurnRef = useRef<LiveConversationTurn | null>(null);
  liveTurnRef.current = liveTurn;
  const finishedLiveTurnsRef = useRef<LiveConversationTurn[]>([]);
  finishedLiveTurnsRef.current = finishedLiveTurns;
  const parallelLiveTurnsRef = useRef<LiveConversationTurn[]>([]);
  parallelLiveTurnsRef.current = parallelLiveTurns;
  const isParallelWaveRef = useRef(false);
  const overlayQueueRef = useRef<Array<{ agentId: string; turnId: string; event: unknown }>>([]);
  const pendingPostRef = useRef<{ key: string; text: string } | null>(null);
  const refreshNowRef = useRef<(() => void) | null>(null);
  const roomBoardRef = useRef<RoomBoard | null>(roomBoard);
  roomBoardRef.current = roomBoard;
  const channelEntryCacheRef = useRef<ChannelEntryCache>(new Map());
  const conversationItemCacheRef = useRef<ConversationItemCache>(new Map());

  const memberIds = useMemo(
    () => view?.channel?.members.map((member) => member.agent_id) ?? [agent.id],
    [agent.id, view?.channel?.members],
  );
  const memberCount = memberIds.length;

  const agentsById = useMemo(
    () => new Map(agents.map((candidate) => [candidate.id, candidate])),
    [agents],
  );
  const agentsByName = useMemo(
    () => new Map(agents.map((candidate) => [candidate.name, candidate])),
    [agents],
  );

  const persistedPeerMessageIds = useMemo(
    () =>
      new Set(
        view?.session.messages
          .map((message) => messageMetadata(message)?.message_id)
          .filter((id): id is string => Boolean(id)) ?? [],
      ),
    [view?.session.messages],
  );

  const pendingInboundEvents = useMemo(
    () =>
      view?.messaging.events.filter(
        (event): event is AgentMessageReceivedEvent =>
          isMessageReceivedEvent(event) &&
          Boolean(event.message_id) &&
          !persistedPeerMessageIds.has(event.message_id!),
      ) ?? [],
    [persistedPeerMessageIds, view?.messaging.events],
  );

  const outboundReplyEvents = useMemo(
    () =>
      view?.messaging.events.filter(
        (event): event is AgentMessageSentEvent =>
          isMessageSentEvent(event) && event.payload.kind === "reply",
      ) ?? [],
    [view?.messaging.events],
  );

  const hasWorkingPeerTask = useMemo(() => {
    const seenTasks = new Set<string>();
    const events = view?.messaging.events;
    if (!events?.length) return false;
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const event = events[i];
      if (!isTaskEvent(event) || !event.task_id || seenTasks.has(event.task_id)) continue;
      seenTasks.add(event.task_id);
      if (event.event_type === "task_working") return true;
    }
    return false;
  }, [view?.messaging.events]);

  const agentIsWorking =
    sending ||
    hasWorkingPeerTask ||
    Boolean(liveTurn && !liveTurn.endTime) ||
    waitReasonIsWorking(view?.wait_reason);

  const runIsActive =
    Boolean(
      view?.active_run &&
        ![
          "completed",
          "completed_with_errors",
          "failed",
          "cancelled",
          "interrupted",
        ].includes(view.active_run.run.status),
    ) || (view?.queued_runs?.length ?? 0) > 0;

  const runningSpeakersCount =
    view?.active_run?.turns?.filter((turn) => turn.status === "running").length ?? 0;
  isParallelWaveRef.current = runningSpeakersCount > 1;

  const showStop = runIsActive || waitReasonIsWorking(view?.wait_reason) || agentIsWorking;

  const latestTaskEventByMessageId = useMemo(() => {
    const map = new Map<string, AgentTaskEvent>();
    const events = view?.messaging.events;
    if (!events) return map;
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const candidate = events[i];
      if (candidate.message_id && isTaskEvent(candidate) && !map.has(candidate.message_id)) {
        map.set(candidate.message_id, candidate);
      }
    }
    return map;
  }, [view?.messaging.events]);

  const deliveryStatus = useCallback(
    (messageId?: string, completedLabel = "Completed") => {
      if (!messageId) return null;
      const event = latestTaskEventByMessageId.get(messageId);
      if (!event) return null;
      if (event.event_type === "task_working") return "Working…";
      if (event.event_type === "task_completed") return completedLabel;
      if (event.event_type === "task_failed") {
        return `Failed: ${event.payload.error || "delivery failed"}`;
      }
      if (event.event_type === "task_needs_attention") {
        return `Needs attention: ${event.payload.error || "execution was interrupted"}`;
      }
      return null;
    },
    [latestTaskEventByMessageId],
  );

  const loadConversation = useCallback(
    async (silent = false) => {
      const generation = ++loadGenerationRef.current;
      if (!silent) {
        setLoading(true);
      }
      setError(null);
      try {
        const result = channelId
          ? await invoke<AgentConversationView>("open_agent_channel", { channelId })
          : await invoke<AgentConversationView>("open_agent_conversation", {
              agentId: agent.id,
              projectId: activeProjectId ?? "__adhoc_chat__",
            });
        if (generation !== loadGenerationRef.current) return;
        conversationIdRef.current = result.conversation.id;
        setView((current) =>
          current && channelViewSignature(current) === channelViewSignature(result)
            ? current
            : result,
        );
        const nextApprovals = result.approvals ?? [];
        setPendingApprovals((current) =>
          approvalsSignature(current) === approvalsSignature(nextApprovals)
            ? current
            : nextApprovals,
        );
        setCachedConversation(routeCacheKey, result, result.room_board ?? roomBoardRef.current);
        if (result.room_board !== undefined) {
          const board = result.room_board;
          if (board) {
            setRoomBoard((current) =>
              roomBoardSignature(current) === roomBoardSignature(board) ? current : board,
            );
          }
        } else {
          void invoke<RoomBoard>("get_channel_room_board", {
            channelId: result.conversation.id,
          })
            .then((board) => {
              if (generation === loadGenerationRef.current && board) {
                setRoomBoard((current) =>
                  roomBoardSignature(current) === roomBoardSignature(board) ? current : board,
                );
                setCachedConversation(routeCacheKey, result, board);
              }
            })
            .catch(() => undefined);
        }
      } catch (reason) {
        if (generation !== loadGenerationRef.current) return;
        setError(String(reason));
      } finally {
        if (generation === loadGenerationRef.current) setLoading(false);
      }
    },
    [activeProjectId, agent.id, channelId, routeCacheKey],
  );

  const clearStreamBatchRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    routeGenerationRef.current += 1;
    const cached = getCachedConversation(routeCacheKey);
    clearStreamBatchRef.current?.();
    channelEntryCacheRef.current.clear();
    conversationItemCacheRef.current.clear();
    setView(cached?.view ?? null);
    setRoomBoard(cached?.roomBoard ?? null);
    setLoading(!cached);
    setSettingsOpen(false);
    setSending(false);
    setPendingUserMessage(null);
    setPendingApprovals(cached?.view.approvals ?? []);
    setResolvingApprovals({});
    liveTurnRef.current = null;
    finishedLiveTurnsRef.current = [];
    parallelLiveTurnsRef.current = [];
    setLiveTurn(null);
    setFinishedLiveTurns([]);
    setParallelLiveTurns([]);
    conversationIdRef.current = cached?.view.conversation.id ?? null;
    overlayQueueRef.current = [];
    pendingPostRef.current = null;
    void loadConversation(Boolean(cached));
    return () => {
      routeGenerationRef.current += 1;
      loadGenerationRef.current += 1;
      clearStreamBatchRef.current?.();
    };
  }, [loadConversation, routeCacheKey]);

  // Approval events
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let mounted = true;
    void listen<AgentConversationApproval>("agent-conversation-approval", (event) => {
      if (!mounted || event.payload.conversation_id !== conversationIdRef.current) return;
      setPendingApprovals((current) => {
        if (event.payload.event_type === "resolved") {
          return current.filter((approval) => approval.prompt_id !== event.payload.prompt_id);
        }
        return event.payload.event_type === "required"
          ? [
              ...current.filter((approval) => approval.prompt_id !== event.payload.prompt_id),
              event.payload,
            ]
          : current;
      });
    }).then((dispose) => {
      if (mounted) unlisten = dispose;
      else dispose();
    });
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, []);

  // Live overlay events (coalesced per animation frame outside tests to avoid
  // per-token React re-renders, and immediately triggers refresh on run-level updates)
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let mounted = true;
    let pendingBatch: Array<{
      conversationId: string;
      agentId: string;
      turnId: string;
      event: unknown;
    }> = [];
    let rafId: number | null = null;

    clearStreamBatchRef.current = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      pendingBatch = [];
    };

    const flushBatch = () => {
      rafId = null;
      if (!mounted || pendingBatch.length === 0) return;
      const activeConvId = conversationIdRef.current;
      const batch = activeConvId
        ? pendingBatch.filter((item) => item.conversationId === activeConvId)
        : [];
      pendingBatch = [];
      if (batch.length === 0) return;
      if (isParallelWaveRef.current) {
        let nextParallel = parallelLiveTurnsRef.current;
        for (const incoming of batch) {
          nextParallel = applyConcurrentOverlayEvent(nextParallel, incoming);
        }
        parallelLiveTurnsRef.current = nextParallel;
        setParallelLiveTurns(nextParallel);
        return;
      }
      let state = {
        live: liveTurnRef.current,
        parked: finishedLiveTurnsRef.current,
        queued: overlayQueueRef.current,
      };
      const prevLive = state.live;
      const prevParked = state.parked;
      for (const incoming of batch) {
        state = applyOverlayEvent(state, incoming);
      }
      overlayQueueRef.current = state.queued;
      finishedLiveTurnsRef.current = state.parked;
      liveTurnRef.current = state.live;
      if (state.parked !== prevParked) {
        setFinishedLiveTurns(state.parked);
      }
      if (state.live !== prevLive) {
        setLiveTurn(state.live);
      }
    };

    const scheduleFlush = () => {
      if (import.meta.env.VITEST || typeof requestAnimationFrame !== "function") {
        flushBatch();
        return;
      }
      if (rafId !== null) return;
      rafId = requestAnimationFrame(flushBatch);
    };

    type ChannelEventItem = {
      conversation_id?: string;
      channel_id?: string;
      agent_id?: string;
      turn_id?: string;
      event?: unknown;
      run_updated?: boolean;
    };

    const handleIncomingItems = (items: ChannelEventItem[]) => {
      if (!mounted) return;
      let needsRefresh = false;
      for (let i = 0; i < items.length; i += 1) {
        const item = items[i];
        if (!item) continue;
        const targetId = item.conversation_id ?? item.channel_id;
        if (!targetId || targetId !== conversationIdRef.current) continue;
        if (item.run_updated || !item.event) {
          needsRefresh = true;
          continue;
        }
        pendingBatch.push({
          conversationId: targetId,
          agentId: item.agent_id ?? "",
          turnId: item.turn_id ?? "",
          event: item.event,
        });
      }
      if (needsRefresh) {
        if (rafId !== null) {
          cancelAnimationFrame(rafId);
          rafId = null;
        }
        flushBatch();
        refreshNowRef.current?.();
      } else if (pendingBatch.length > 0) {
        scheduleFlush();
      }
    };

    void listen<ChannelEventItem[]>("agent-conversation-event-batch", (event) => {
      if (!mounted || !Array.isArray(event.payload)) return;
      handleIncomingItems(event.payload);
    }).then((dispose) => {
      if (mounted) unlisten = dispose;
      else dispose();
    });
    return () => {
      mounted = false;
      clearStreamBatchRef.current = null;
      if (rafId !== null) cancelAnimationFrame(rafId);
      rafId = null;
      pendingBatch = [];
      unlisten?.();
    };
  }, []);

  // Event-driven refresh with trailing-refresh coalescing (never drops mid-flight
  // run_updated notifications) + slow 4s safety fallback ONLY while a run is active.
  useEffect(() => {
    if (!view) return;
    let cancelled = false;
    let refreshing = false;
    let pendingRefresh = false;

    const refresh = async () => {
      if (cancelled) return;
      if (refreshing) {
        pendingRefresh = true;
        return;
      }
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      refreshing = true;
      try {
        do {
          pendingRefresh = false;
          const openId = channelId ?? conversationIdRef.current ?? view.conversation.id;
          const result = await invoke<AgentConversationView>("open_agent_channel", {
            channelId: openId,
          });
          if (cancelled) return;
          conversationIdRef.current = result.conversation.id;
          const nextApprovals = result.approvals ?? [];
          setPendingApprovals((current) =>
            approvalsSignature(current) === approvalsSignature(nextApprovals)
              ? current
              : nextApprovals,
          );
          const currentView = viewRef.current;
          const viewChanged =
            !currentView || channelViewSignature(currentView) !== channelViewSignature(result);
          if (viewChanged) {
            setView(result);
          }
          const embeddedBoard = result.room_board;
          if (embeddedBoard !== undefined) {
            if (embeddedBoard) {
              setRoomBoard((current) =>
                roomBoardSignature(current) === roomBoardSignature(embeddedBoard)
                  ? current
                  : embeddedBoard,
              );
            }
            if (viewChanged) {
              setCachedConversation(
                routeCacheKey,
                result,
                embeddedBoard ?? roomBoardRef.current,
              );
            }
          } else if (viewChanged) {
            setCachedConversation(routeCacheKey, result, roomBoardRef.current);
            void invoke<RoomBoard>("get_channel_room_board", {
              channelId: result.conversation.id,
            })
              .then((board) => {
                if (!cancelled && board) {
                  setRoomBoard((current) =>
                    roomBoardSignature(current) === roomBoardSignature(board) ? current : board,
                  );
                  setCachedConversation(routeCacheKey, result, board);
                }
              })
              .catch(() => undefined);
          }
        } while (pendingRefresh && !cancelled);
      } catch {
        // Suppress transient network/IPC errors during refresh
      } finally {
        refreshing = false;
      }
    };

    refreshNowRef.current = () => void refresh();

    const handleFocus = () => {
      void refresh();
    };
    window.addEventListener("focus", handleFocus);

    let timer: number | undefined;
    if (runIsActive) {
      timer = window.setInterval(() => void refresh(), 4000);
    }

    return () => {
      cancelled = true;
      refreshNowRef.current = null;
      window.removeEventListener("focus", handleFocus);
      if (timer !== undefined) window.clearInterval(timer);
    };
  }, [channelId, routeCacheKey, runIsActive, view?.conversation.id]);

  useEffect(() => {
    if ((sending || hasWorkingPeerTask) && !liveTurn) {
      setLiveTurn(createLiveTurn("pending"));
    }
  }, [hasWorkingPeerTask, liveTurn, sending]);

  useEffect(() => {
    if (!runIsActive && !sending && parallelLiveTurns.length > 0) {
      parallelLiveTurnsRef.current = [];
      setParallelLiveTurns([]);
    }
    if (sending || !shouldClearLiveTurn({ liveTurn, runActive: runIsActive })) return;
    overlayQueueRef.current = [];
    finishedLiveTurnsRef.current = [];
    liveTurnRef.current = null;
    setLiveTurn(null);
    setFinishedLiveTurns([]);
  }, [liveTurn, parallelLiveTurns.length, runIsActive, sending]);

  // Incremental grouping keeps referential identity of untouched historical turns across polls.
  const conversationItems = useMemo(
    () =>
      view?.entries && view.entries.length > 0
        ? groupChannelEntries(view.entries, channelEntryCacheRef.current)
        : groupConversationItems(view?.session.messages ?? [], conversationItemCacheRef.current),
    [view?.entries, view?.session.messages],
  );

  const trailingUser = useMemo(
    () => trailingUserContent(conversationItems),
    [conversationItems],
  );

  const trailingUserKey = useMemo(() => {
    for (let index = conversationItems.length - 1; index >= 0; index -= 1) {
      const item = conversationItems[index];
      if (item.type === "user") return item.key;
      if (item.type === "system" || item.type === "card") continue;
      return null;
    }
    return null;
  }, [conversationItems]);

  const showPendingUser = Boolean(pendingUserMessage) && pendingUserMessage !== trailingUser;

  const extraPendingMessages = useMemo(
    () =>
      (view?.pending_messages ?? []).filter((message) => {
        if (showPendingUser && message.content === pendingUserMessage) return false;
        return message.content !== trailingUser;
      }),
    [pendingUserMessage, showPendingUser, trailingUser, view?.pending_messages],
  );

  const placedReplies = useMemo(
    () => placeOutboundReplyReceipts(conversationItems, outboundReplyEvents),
    [conversationItems, outboundReplyEvents],
  );

  const showLiveTurn = liveTurn != null;

  const visibleFinishedLiveTurns = useMemo(
    () => parkedTurnsStillNeeded(finishedLiveTurns, conversationItems),
    [finishedLiveTurns, conversationItems],
  );

  const { live: liveReplyReceipts, history: historyLeftoverReceipts } = useMemo(() => {
    if (placedReplies.leftover.length === 0) {
      return { live: EMPTY_REPLY_RECEIPTS, history: EMPTY_REPLY_RECEIPTS };
    }
    return splitLiveAndHistoryReceipts(placedReplies.leftover, liveTurn);
  }, [liveTurn, placedReplies.leftover]);

  const send = useCallback(
    async (
      rawText: string,
      selectedMentions: SelectedAgentMention[],
      onClearDraft: () => void,
    ) => {
      const text = rawText.trim();
      if (!text || !view || sending) return;
      const mentions = resolveChannelMentions(text, selectedMentions, agents, memberIds);
      const members = view.channel?.members;
      for (const mentioned of mentions) {
        if (members && !members.some((member) => member.agent_id === mentioned.agent_id)) {
          const name =
            agentsById.get(mentioned.agent_id)?.name ?? mentioned.agent_id;
          const joined = await confirm({
            title: `Add ${name}?`,
            message: `Add ${name} to this channel? They will see this history, then this message will run.`,
            confirmLabel: "Add and send",
            cancelLabel: "Cancel",
          });
          if (!joined) return;
        }
      }
      const sendRouteGen = routeGenerationRef.current;
      const targetConvId = view.conversation.id;
      const targetCacheKey = routeCacheKey;
      setSending(true);
      setPendingUserMessage(text);
      setError(null);
      onClearDraft();
      setFinishedLiveTurns([]);
      const pending = pendingPostRef.current;
      const idempotencyKey =
        pending && pending.text === text ? pending.key : crypto.randomUUID();
      pendingPostRef.current = { key: idempotencyKey, text };
      try {
        const result = await invoke<AgentConversationSendResult>(
          "send_agent_conversation_message",
          {
            conversationId: targetConvId,
            input: text,
            agentMentions: mentions.length ? mentions : undefined,
            idempotencyKey,
          },
        );
        // Always update the sent channel's cache, but only mutate live UI if still on the same channel.
        setCachedConversation(
          targetCacheKey,
          result.view,
          result.view.room_board ?? null,
        );
        if (sendRouteGen !== routeGenerationRef.current) return;
        pendingPostRef.current = null;
        setView(result.view);
        if (result.view.room_board) {
          setRoomBoard(result.view.room_board);
        }
        setPendingUserMessage(null);
      } catch (reason) {
        if (sendRouteGen !== routeGenerationRef.current) return;
        setPendingUserMessage(null);
        setLiveTurn(null);
        setFinishedLiveTurns([]);
        composerRef.current?.restoreText(text);
        setError(String(reason));
        await loadConversation(true);
      } finally {
        if (sendRouteGen === routeGenerationRef.current) {
          setSending(false);
        }
      }
    },
    [agents, agentsById, confirm, loadConversation, memberIds, routeCacheKey, sending, view],
  );

  const respondToApproval = useCallback(
    async (
      approval: AgentConversationApprovalRequired,
      choice: string,
      options?: { feedback?: string; usePrefix?: boolean },
    ) => {
      const actionRouteGen = routeGenerationRef.current;
      const approvalKey = `${approval.turn_id}:${approval.prompt_id}`;
      setResolvingApprovals((current) => ({ ...current, [approvalKey]: choice }));
      try {
        const payload: Record<string, unknown> = {
          turnId: approval.turn_id,
          promptId: approval.prompt_id,
          choice,
        };
        if (options?.feedback !== undefined) payload.feedback = options.feedback;
        if (options?.usePrefix !== undefined) payload.usePrefix = options.usePrefix;
        await invoke("approve_agent_conversation_tool", payload);
        if (actionRouteGen !== routeGenerationRef.current) return;
        setPendingApprovals((current) =>
          current.filter((candidate) => candidate.prompt_id !== approval.prompt_id),
        );
      } catch (reason) {
        if (actionRouteGen !== routeGenerationRef.current) return;
        setError(String(reason));
      } finally {
        if (actionRouteGen === routeGenerationRef.current) {
          setResolvingApprovals((current) => {
            if (!(approvalKey in current)) return current;
            const next = { ...current };
            delete next[approvalKey];
            return next;
          });
        }
      }
    },
    [],
  );

  const stopRun = useCallback(async () => {
    if (!view) return;
    const actionRouteGen = routeGenerationRef.current;
    try {
      await invoke("stop_channel_run", {
        channelId: view.conversation.id,
        runId: view.active_run?.run.id,
      });
      if (actionRouteGen === routeGenerationRef.current) {
        await loadConversation(true);
      }
    } catch (reason) {
      if (actionRouteGen === routeGenerationRef.current) {
        setError(String(reason));
      }
    }
  }, [loadConversation, view]);

  const retryInterrupted = useCallback(async () => {
    const run = view?.active_run;
    const turn = run?.turns.find(
      (item) => item.status === "interrupted" || item.status === "failed",
    );
    if (!view || !run || !turn) return;
    const actionRouteGen = routeGenerationRef.current;
    try {
      await invoke("retry_channel_turn", {
        channelId: view.conversation.id,
        runId: run.run.id,
        turnId: turn.id,
      });
      if (actionRouteGen === routeGenerationRef.current) {
        await loadConversation(true);
      }
    } catch (reason) {
      if (actionRouteGen === routeGenerationRef.current) {
        setError(String(reason));
      }
    }
  }, [loadConversation, view]);

  const waitLabel = channelWaitLabel(
    pendingUserMessage || sending ? view?.wait_reason ?? "waiting_for_agent" : view?.wait_reason,
    pendingApprovals.length,
  );

  const headerTitle =
    (view?.channel ? channelDisplayTitle(view.channel, agentsById) : "") || agent.name;

  const currentSpeakerId = view?.active_run?.run.current_speaker || undefined;
  const currentSpeaker = currentSpeakerId ? agentsById.get(currentSpeakerId)?.name : undefined;

  const workStatus = channelWorkStatus(
    view?.active_run?.turns ?? [],
    (id) => agentsById.get(id)?.name || id,
    currentSpeakerId,
  );

  const headerStatus =
    waitLabel && waitLabel !== "Waiting for agent"
      ? waitLabel
      : workStatus ??
        waitLabel ??
        (currentSpeaker ? `${currentSpeaker} is speaking` : agentIsWorking ? "Working" : "Ready");

  const leadName = view?.channel?.lead_agent_id
    ? agentsById.get(view.channel.lead_agent_id)?.name || agent.name
    : agent.name;
  const isRoundtable = view?.channel?.collaboration_mode === "roundtable";
  const headerMeta =
    memberCount > 1
      ? isRoundtable
        ? `${memberCount} members · Roundtable`
        : `${memberCount} members · Lead: ${leadName}`
      : shortModelLabel(agent.model);

  const channelMembers = useMemo(
    () =>
      memberIds
        .map((id) => agentsById.get(id))
        .filter((item): item is AgentDef => Boolean(item)),
    [agentsById, memberIds],
  );

  const activeSpeakerIds = useMemo(() => {
    const active = new Set<string>();
    for (const turn of view?.active_run?.turns ?? []) {
      if (turn.status === "running") active.add(turn.agent_id);
    }
    if (currentSpeakerId) active.add(currentSpeakerId);
    for (const live of parallelLiveTurns) {
      if (live.agentId) active.add(live.agentId);
    }
    return Array.from(active);
  }, [currentSpeakerId, parallelLiveTurns, view?.active_run?.turns]);

  const queueDepth = view?.queued_runs?.length ?? 0;
  const passFold = useMemo(
    () => foldPassedTurns(view?.active_run?.turns ?? []),
    [view?.active_run?.turns],
  );
  const queuedRuns = view?.queued_runs ?? EMPTY_QUEUED_RUNS;
  const runOutcome = view?.active_run?.outcome;
  const hasHistory = (view?.entries?.length ?? 0) > 0 || (view?.session.messages.length ?? 0) > 0;

  const handleMarkRead = useCallback((sequence: number) => {
    const id = conversationIdRef.current;
    if (!id) return;
    void invoke("mark_channel_read", {
      channelId: id,
      sequence,
    }).catch(() => undefined);
  }, []);

  const maxEntrySequence = useMemo(() => {
    const entries = view?.entries;
    if (!entries?.length) return undefined;
    let max = entries[0].sequence;
    for (let i = 1; i < entries.length; i += 1) {
      if (entries[i].sequence > max) max = entries[i].sequence;
    }
    return max;
  }, [view?.entries]);

  const handleOpenSettings = useCallback(() => {
    if (memberCount > 1 && view?.channel) {
      setSettingsOpen(true);
    } else if (onOpenAgentSettings) {
      onOpenAgentSettings();
    }
  }, [memberCount, onOpenAgentSettings, view?.channel]);

  const handleRetryInterrupted = useCallback(() => {
    void retryInterrupted();
  }, [retryInterrupted]);

  const handleStop = useCallback(() => {
    void stopRun();
  }, [stopRun]);

  const handleCloseSettings = useCallback(() => {
    setSettingsOpen(false);
  }, []);

  const handleClearError = useCallback(() => {
    setError(null);
  }, []);

  const handlePrefillInput = useCallback((text: string) => {
    composerRef.current?.prefill(text);
  }, []);

  const handleUpdatedChannel = useCallback(
    (channel: NonNullable<AgentConversationView["channel"]>) => {
      setView((current) => {
        if (!current) return current;
        const updated = { ...current, channel };
        setCachedConversation(routeCacheKey, updated, roomBoardRef.current);
        return updated;
      });
    },
    [routeCacheKey],
  );

  const containerStyle = useMemo(
    () =>
      ({
        "--current-agent-color": resolveAgentColor(agent.name, agent.color),
      }) as React.CSSProperties,
    [agent.name, agent.color],
  );

  const conversationKey = view?.conversation.id ?? routeCacheKey;
  const isStreaming =
    showLiveTurn || parallelLiveTurns.length > 0 || agentIsWorking || runIsActive;

  const activeTodo = useMemo(
    () =>
      extractLatestActiveTodo({
        liveTurn,
        parallelLiveTurns,
        visibleFinishedLiveTurns,
        conversationItems,
      }),
    [conversationItems, liveTurn, parallelLiveTurns, visibleFinishedLiveTurns],
  );

  const activeTodoSpeaker =
    memberCount > 1 && activeTodo?.agentId
      ? agentsById.get(activeTodo.agentId)?.name
      : undefined;

  return (
    <div className="agent-conversation" style={containerStyle}>
      <ConversationHeader
        title={headerTitle}
        status={headerStatus}
        meta={headerMeta}
        agentIsWorking={agentIsWorking}
        waitLabel={waitLabel}
        agentName={agent.name}
        agentColor={agent.color}
        memberCount={memberCount}
        members={channelMembers}
        activeSpeakerIds={activeSpeakerIds}
        hasChannel={Boolean(view?.channel)}
        onOpenSettings={handleOpenSettings}
      />

      <RoomBoardBar key={routeCacheKey} board={roomBoard} />

      <ConversationTimeline
        conversationKey={conversationKey}
        loading={loading}
        isStreaming={isStreaming}
        hasHistory={hasHistory}
        agentName={agent.name}
        agentColor={agent.color}
        agentDescription={agent.description}
        agentModel={agent.model}
        agentToolsCount={agent.tools.length}
        agentMemoryEnabled={agent.memory_enabled === 1}
        channelInstructions={view?.channel?.instructions}
        channelMembers={channelMembers}
        headerTitle={headerTitle}
        memberCount={memberCount}
        conversationItems={conversationItems}
        liveTurn={liveTurn}
        parallelLiveTurns={parallelLiveTurns}
        activeRunId={view?.active_run?.run.id}
        agentsById={agentsById}
        agentsByName={agentsByName}
        trailingUserKey={trailingUserKey}
        showPendingUser={showPendingUser}
        pendingUserMessage={pendingUserMessage}
        extraPendingMessages={extraPendingMessages}
        waitLabel={waitLabel}
        placedReplies={placedReplies}
        historyLeftoverReceipts={historyLeftoverReceipts}
        liveReplyReceipts={liveReplyReceipts}
        visibleFinishedLiveTurns={visibleFinishedLiveTurns}
        pendingInboundEvents={pendingInboundEvents}
        pendingApprovals={pendingApprovals}
        resolvingApprovals={resolvingApprovals}
        passFold={passFold}
        runOutcome={runOutcome}
        queuedRuns={queuedRuns}
        waitReason={view?.wait_reason}
        deliveryStatus={deliveryStatus}
        onSetInput={handlePrefillInput}
        onRespondApproval={respondToApproval}
        onRetryInterrupted={handleRetryInterrupted}
        onMarkRead={handleMarkRead}
        maxEntrySequence={maxEntrySequence}
      />

      <AgentTodoDock todo={activeTodo} speakerName={activeTodoSpeaker} />

      <ConversationComposer
        ref={composerRef}
        draftKey={routeCacheKey}
        placeholder={
          memberCount > 1
            ? "Message the channel… @all or @name"
            : `Message ${agent.name}… Use @ to bring someone in`
        }
        disabled={loading}
        sending={sending}
        showStop={showStop}
        queueDepth={queueDepth}
        error={error}
        memberIds={memberIds}
        agentsById={agentsById}
        onClearError={handleClearError}
        onSubmit={send}
        onStop={handleStop}
      />

      {settingsOpen && view?.channel && (
        <ChannelSettingsModal
          isOpen={settingsOpen}
          channel={view.channel}
          agents={agents}
          onClose={handleCloseSettings}
          onUpdated={handleUpdatedChannel}
        />
      )}
      {dialogElement}
    </div>
  );
}
