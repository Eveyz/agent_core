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
  insertAgentMentionToken,
  insertAllMentionToken,
  resolveChannelMentions,
  type SelectedAgentMention,
} from "../chat/agentMentions";
import { channelDisplayTitle } from "./channelDisplayTitle";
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
  trailingUserContent,
  type LiveConversationTurn,
} from "./conversationTurns";
import { useConfirmDialog } from "../ui/DialogManager";
import { ChannelSettingsModal } from "../ui/ChannelSettingsModal";
import { channelWaitLabel } from "./channelWaitReason";
import { channelWorkStatus } from "./channelWorkStatus";
import { resolveAgentColor, shortModelLabel } from "./agentIdentity";
import { ConversationHeader } from "./chat/ConversationHeader";
import { RoomBoardBar } from "./chat/RoomBoardBar";
import { ConversationTimeline } from "./chat/ConversationTimeline";
import { ConversationComposer } from "./chat/ConversationComposer";
import type { MentionOption } from "./chat/MentionPicker";
import "./AgentConversationChat.css";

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
    board.decisions.join("\0"),
    board.open_questions.join("\0"),
    board.notes.join("\0"),
    board.artifacts.join("\0"),
  ].join("|");
}

function channelViewSignature(view: AgentConversationView): string {
  const run = view.active_run?.run;
  const turns = view.active_run?.turns
    ?.map((turn) => `${turn.id}:${turn.status}:${turn.agent_post_id ?? ""}`)
    .join(",") ?? "";
  return [
    view.messaging.next_sequence,
    view.session.messages.length,
    view.entries?.length ?? 0,
    run?.id ?? "",
    run?.status ?? "",
    run?.current_speaker ?? "",
    turns,
    view.wait_reason ?? "",
    view.queued_runs?.length ?? 0,
    view.pending_messages?.length ?? 0,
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

  const [view, setView] = useState<AgentConversationView | null>(null);
  const [input, setInput] = useState("");
  const [selectedMentions, setSelectedMentions] = useState<SelectedAgentMention[]>([]);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [loading, setLoading] = useState(true);
  const [sending, setSending] = useState(false);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);
  const [pendingUserMessage, setPendingUserMessage] = useState<string | null>(null);
  const [pendingApprovals, setPendingApprovals] = useState<AgentConversationApprovalRequired[]>([]);
  const [resolvingApprovals, setResolvingApprovals] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [liveTurn, setLiveTurn] = useState<LiveConversationTurn | null>(null);
  const [finishedLiveTurns, setFinishedLiveTurns] = useState<LiveConversationTurn[]>([]);
  const [parallelLiveTurns, setParallelLiveTurns] = useState<LiveConversationTurn[]>([]);
  const [roomBoard, setRoomBoard] = useState<RoomBoard | null>(null);

  const conversationIdRef = useRef<string | null>(null);
  const loadGenerationRef = useRef(0);
  const liveStartedMessageCountRef = useRef(0);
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

  // Mention parsing
  const mentionQuery = useMemo(() => {
    const match = input.match(/(?:^|\s)@([^\s]*)$/u);
    return match?.[1]?.toLowerCase() ?? null;
  }, [input]);

  const memberIds = useMemo(
    () => view?.channel?.members.map((member) => member.agent_id) ?? [agent.id],
    [agent.id, view?.channel?.members],
  );
  const memberCount = memberIds.length;

  const mentionOptions = useMemo((): MentionOption[] => {
    if (mentionQuery === null) return [];
    const selected = new Set(selectedMentions.map((mention) => mention.agent_id));
    const options: MentionOption[] = [];
    if (memberCount > 1 && "all".startsWith(mentionQuery)) {
      options.push({
        kind: "all",
        id: "all",
        name: "all",
        description: "Everyone in this channel",
      });
    }
    for (const agentId of memberIds) {
      const candidate = agents.find((item) => item.id === agentId);
      if (!candidate || selected.has(candidate.id)) continue;
      if (!candidate.name.toLowerCase().replace(/\s+/g, "_").startsWith(mentionQuery)) continue;
      options.push({
        kind: "agent",
        id: candidate.id,
        agent: candidate,
        name: candidate.name,
        description: candidate.description || "Custom agent",
      });
    }
    return options;
  }, [agents, memberCount, memberIds, mentionQuery, selectedMentions]);

  const mentionPickerOpen = mentionOptions.length > 0 && !mentionDismissed;

  useEffect(() => {
    setMentionIndex(0);
    setMentionDismissed(false);
  }, [mentionQuery]);

  useEffect(() => {
    setMentionIndex((current) =>
      mentionOptions.length === 0 ? 0 : Math.min(current, mentionOptions.length - 1),
    );
  }, [mentionOptions.length]);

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
    for (const event of [...(view?.messaging.events ?? [])].reverse()) {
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

  const loadConversation = useCallback(async () => {
    const generation = ++loadGenerationRef.current;
    setLoading(true);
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
      setView(result);
      setPendingApprovals(result.approvals ?? []);
      void invoke<RoomBoard>("get_channel_room_board", {
        channelId: result.conversation.id,
      })
        .then((board) => {
          if (generation === loadGenerationRef.current && board) {
            setRoomBoard(board);
          }
        })
        .catch(() => undefined);
      window.dispatchEvent(new Event("agent-conversations-changed"));
    } catch (reason) {
      if (generation !== loadGenerationRef.current) return;
      setError(String(reason));
    } finally {
      if (generation === loadGenerationRef.current) setLoading(false);
    }
  }, [activeProjectId, agent.id, channelId]);

  useEffect(() => {
    setView(null);
    setInput("");
    setSelectedMentions([]);
    setSettingsOpen(false);
    setSending(false);
    setPendingUserMessage(null);
    setPendingApprovals([]);
    setResolvingApprovals({});
    setLiveTurn(null);
    setFinishedLiveTurns([]);
    setParallelLiveTurns([]);
    setRoomBoard(null);
    liveStartedMessageCountRef.current = 0;
    conversationIdRef.current = null;
    overlayQueueRef.current = [];
    pendingPostRef.current = null;
    void loadConversation();
    return () => {
      loadGenerationRef.current += 1;
    };
  }, [loadConversation]);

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
    let pendingBatch: Array<{ agentId: string; turnId: string; event: unknown }> = [];
    let rafId: number | null = null;

    const flushBatch = () => {
      rafId = null;
      if (!mounted || pendingBatch.length === 0) return;
      const batch = pendingBatch;
      pendingBatch = [];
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

    void listen<{
      conversation_id?: string;
      channel_id?: string;
      agent_id?: string;
      turn_id?: string;
      event?: unknown;
      run_updated?: boolean;
    }>("agent-conversation-event", (event) => {
      if (!mounted) return;
      const targetId = event.payload.conversation_id ?? event.payload.channel_id;
      if (!targetId || targetId !== conversationIdRef.current) return;
      if (event.payload.run_updated || !event.payload.event) {
        flushBatch();
        refreshNowRef.current?.();
        window.dispatchEvent(new Event("agent-conversations-changed"));
        return;
      }
      pendingBatch.push({
        agentId: event.payload.agent_id ?? "",
        turnId: event.payload.turn_id ?? "",
        event: event.payload.event,
      });
      scheduleFlush();
    }).then((dispose) => {
      if (mounted) unlisten = dispose;
      else dispose();
    });
    return () => {
      mounted = false;
      if (rafId !== null) cancelAnimationFrame(rafId);
      rafId = null;
      pendingBatch = [];
      unlisten?.();
    };
  }, []);

  // Smart polling: poll only when a run is active or agent is working; plus focus & event refresh
  useEffect(() => {
    if (!view) return;
    let cancelled = false;
    let refreshing = false;

    const refresh = async () => {
      if (refreshing || cancelled) return;
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      refreshing = true;
      try {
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
        let viewChanged = false;
        setView((current) => {
          if (current && channelViewSignature(current) === channelViewSignature(result)) {
            return current;
          }
          viewChanged = true;
          window.dispatchEvent(new Event("agent-conversations-changed"));
          return result;
        });
        if (viewChanged || runIsActive || agentIsWorking) {
          void invoke<RoomBoard>("get_channel_room_board", {
            channelId: result.conversation.id,
          })
            .then((board) => {
              if (!cancelled && board) {
                setRoomBoard((current) =>
                  roomBoardSignature(current) === roomBoardSignature(board) ? current : board,
                );
              }
            })
            .catch(() => undefined);
        }
      } catch {
        // Suppress transient network/IPC errors during polling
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
    if (runIsActive || agentIsWorking) {
      timer = window.setInterval(() => void refresh(), 1500);
    }

    return () => {
      cancelled = true;
      refreshNowRef.current = null;
      window.removeEventListener("focus", handleFocus);
      if (timer !== undefined) window.clearInterval(timer);
    };
  }, [agentIsWorking, channelId, runIsActive, view?.conversation.id]);

  useEffect(() => {
    if ((sending || hasWorkingPeerTask) && !liveTurn) {
      liveStartedMessageCountRef.current = view?.session.messages.length ?? 0;
      setLiveTurn(createLiveTurn("pending"));
    }
  }, [hasWorkingPeerTask, liveTurn, sending, view?.session.messages.length]);

  const insertMention = useCallback((option: MentionOption) => {
    if (option.kind === "all") {
      setInput((current) => insertAllMentionToken(current));
    } else {
      const token = `@${option.agent.name.trim().replace(/\s+/g, "_")}`;
      setInput((current) => insertAgentMentionToken(current, option.agent));
      setSelectedMentions((current) => {
        if (current.some((mention) => mention.agent_id === option.agent.id)) return current;
        return [
          ...current,
          {
            agent_id: option.agent.id,
            revision_id: option.agent.updated_at,
            token,
          },
        ];
      });
    }
    setMentionDismissed(true);
    setError(null);
  }, []);

  const removeMention = useCallback((mentioned: SelectedAgentMention) => {
    setSelectedMentions((current) =>
      current.filter((item) => item.agent_id !== mentioned.agent_id),
    );
    setInput((current) => current.replace(mentioned.token, "").replace(/\s{2,}/g, " ").trimStart());
  }, []);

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

  const conversationItems = useMemo(
    () =>
      view?.entries && view.entries.length > 0
        ? groupChannelEntries(view.entries)
        : groupConversationItems(view?.session.messages ?? []),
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
      if (item.type === "system" || item.type === "card" || item.type === "pass_fold") continue;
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

  const liveReplyReceipts = showLiveTurn ? placedReplies.leftover : EMPTY_REPLY_RECEIPTS;
  const historyLeftoverReceipts = showLiveTurn ? EMPTY_REPLY_RECEIPTS : placedReplies.leftover;

  const send = useCallback(async () => {
    const text = input.trim();
    if (!text || !view || sending) return;
    const mentions = resolveChannelMentions(text, selectedMentions, agents, memberIds);
    const members = view.channel?.members;
    for (const mentioned of mentions) {
      if (members && !members.some((member) => member.agent_id === mentioned.agent_id)) {
        const name =
          agents.find((candidate) => candidate.id === mentioned.agent_id)?.name ??
          mentioned.agent_id;
        const joined = await confirm({
          title: `Add ${name}?`,
          message: `Add ${name} to this channel? They will see this history, then this message will run.`,
          confirmLabel: "Add and send",
          cancelLabel: "Cancel",
        });
        if (!joined) return;
      }
    }
    setSending(true);
    setPendingUserMessage(text);
    liveStartedMessageCountRef.current = view.session.messages.length;
    setError(null);
    setInput("");
    setSelectedMentions([]);
    setFinishedLiveTurns([]);
    const pending = pendingPostRef.current;
    const idempotencyKey =
      pending && pending.text === text ? pending.key : crypto.randomUUID();
    pendingPostRef.current = { key: idempotencyKey, text };
    try {
      const result = await invoke<AgentConversationSendResult>(
        "send_agent_conversation_message",
        {
          conversationId: view.conversation.id,
          input: text,
          agentMentions: mentions.length ? mentions : undefined,
          idempotencyKey,
        },
      );
      pendingPostRef.current = null;
      setView(result.view);
      setPendingUserMessage(null);
      window.dispatchEvent(new Event("agent-conversations-changed"));
    } catch (reason) {
      setPendingUserMessage(null);
      setLiveTurn(null);
      setFinishedLiveTurns([]);
      setInput(text);
      setError(String(reason));
      await loadConversation();
    } finally {
      setSending(false);
    }
  }, [agents, confirm, input, loadConversation, memberIds, selectedMentions, sending, view]);

  const respondToApproval = useCallback(
    async (approval: AgentConversationApprovalRequired, choice: string) => {
      const approvalKey = `${approval.turn_id}:${approval.prompt_id}`;
      setResolvingApprovals((current) => ({ ...current, [approvalKey]: choice }));
      try {
        await invoke("approve_agent_conversation_tool", {
          turnId: approval.turn_id,
          promptId: approval.prompt_id,
          choice,
        });
        setPendingApprovals((current) =>
          current.filter((candidate) => candidate.prompt_id !== approval.prompt_id),
        );
      } catch (reason) {
        setError(String(reason));
      } finally {
        setResolvingApprovals((current) => {
          if (!(approvalKey in current)) return current;
          const next = { ...current };
          delete next[approvalKey];
          return next;
        });
      }
    },
    [],
  );

  const stopRun = useCallback(async () => {
    if (!view) return;
    try {
      await invoke("stop_channel_run", {
        channelId: view.conversation.id,
        runId: view.active_run?.run.id,
      });
      await loadConversation();
    } catch (reason) {
      setError(String(reason));
    }
  }, [loadConversation, view]);

  const retryInterrupted = useCallback(async () => {
    const run = view?.active_run;
    const turn = run?.turns.find(
      (item) => item.status === "interrupted" || item.status === "failed",
    );
    if (!view || !run || !turn) return;
    try {
      await invoke("retry_channel_turn", {
        channelId: view.conversation.id,
        runId: run.run.id,
        turnId: turn.id,
      });
      await loadConversation();
    } catch (reason) {
      setError(String(reason));
    }
  }, [loadConversation, view]);

  const onKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if (event.nativeEvent.isComposing) return;
      if (mentionPickerOpen) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          setMentionIndex((current) => (current + 1) % mentionOptions.length);
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          setMentionIndex(
            (current) => (current - 1 + mentionOptions.length) % mentionOptions.length,
          );
          return;
        }
        if (event.key === "Enter" || event.key === "Tab") {
          event.preventDefault();
          const option = mentionOptions[mentionIndex];
          if (option) insertMention(option);
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          setMentionDismissed(true);
          return;
        }
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        void send();
      }
    },
    [insertMention, mentionIndex, mentionOptions, mentionPickerOpen, send],
  );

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

  const headerMeta =
    memberCount > 1 ? `${memberCount} members` : shortModelLabel(agent.model);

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

  const handleMarkRead = useCallback(
    (sequence: number) => {
      const id = conversationIdRef.current;
      if (!id) return;
      void invoke("mark_channel_read", {
        channelId: id,
        sequence,
      }).catch(() => undefined);
    },
    [],
  );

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

  const handleSend = useCallback(() => {
    void send();
  }, [send]);

  const handleStop = useCallback(() => {
    void stopRun();
  }, [stopRun]);

  const handleCloseSettings = useCallback(() => {
    setSettingsOpen(false);
  }, []);

  const handleUpdatedChannel = useCallback(
    (channel: NonNullable<AgentConversationView["channel"]>) => {
      setView((current) => (current ? { ...current, channel } : current));
      window.dispatchEvent(new Event("agent-conversations-changed"));
    },
    [],
  );

  const containerStyle = useMemo(
    () =>
      ({
        "--current-agent-color": resolveAgentColor(agent.name, agent.color),
      }) as React.CSSProperties,
    [agent.name, agent.color],
  );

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

      <RoomBoardBar board={roomBoard} />

      <ConversationTimeline
        loading={loading}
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
        onSetInput={setInput}
        onRespondApproval={respondToApproval}
        onRetryInterrupted={handleRetryInterrupted}
        onMarkRead={handleMarkRead}
        maxEntrySequence={maxEntrySequence}
      />

      <ConversationComposer
        input={input}
        onChangeInput={setInput}
        onKeyDown={onKeyDown}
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
        selectedMentions={selectedMentions}
        agentsById={agentsById}
        onRemoveMention={removeMention}
        mentionPickerOpen={mentionPickerOpen}
        mentionOptions={mentionOptions}
        mentionIndex={mentionIndex}
        onSelectMentionIndex={setMentionIndex}
        onInsertMention={insertMention}
        onSend={handleSend}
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
