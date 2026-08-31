import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import SendIcon from "lucide-react/dist/esm/icons/send.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import MessageSquareIcon from "lucide-react/dist/esm/icons/message-square.mjs";
import ZapIcon from "lucide-react/dist/esm/icons/zap.mjs";
import AlertTriangleIcon from "lucide-react/dist/esm/icons/alert-triangle.mjs";
import CheckCircleIcon from "lucide-react/dist/esm/icons/circle-check.mjs";
import StopCircleIcon from "lucide-react/dist/esm/icons/circle-stop.mjs";
import XIcon from "lucide-react/dist/esm/icons/x.mjs";
import SparklesIcon from "lucide-react/dist/esm/icons/sparkles.mjs";
import UsersIcon from "lucide-react/dist/esm/icons/users.mjs";
import { useAppSelector } from "../../hooks/useAppDispatch";
import type {
  AgentConversationApproval,
  AgentConversationApprovalRequired,
  AgentConversationSendResult,
  AgentConversationView,
  AgentDef,
  AgentMessageEvent,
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
  applyOverlayEvent,
  parkedTurnsStillNeeded,
  groupChannelEntries,
  groupConversationItems,
  liveTurnEntry,
  messageMetadata,
  overlayHidesTimelineTurn,
  placeOutboundReplyReceipts,
  shouldClearLiveTurn,
  trailingUserContent,
  type LiveConversationTurn,
} from "./conversationTurns";
import { AgentTurnFrame, ChannelEntryCard, PeerMessageCard, ReplyReceipt } from "./AgentConversationCards";
import { useConfirmDialog } from "../ui/DialogManager";
import { ChannelSettingsModal } from "../ui/ChannelSettingsModal";
import { channelWaitLabel } from "./channelWaitReason";
import { channelWorkStatus } from "./channelWorkStatus";
import "./AgentConversationChat.css";

interface AgentConversationChatProps {
  agent: AgentDef;
  channelId?: string;
  onOpenAgentSettings?: () => void;
}

type MentionOption =
  | { kind: "all"; id: "all"; name: string; description: string }
  | { kind: "agent"; id: string; agent: AgentDef; name: string; description: string };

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

function waitReasonIsWorking(reason?: string | null): boolean {
  return Boolean(
    reason &&
      ["waiting_agent", "waiting_for_agent", "waiting_workspace", "waiting_approval", "waiting_input", "queued_behind_run", "queued"].includes(reason),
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
  const historyRef = useRef<HTMLDivElement>(null);
  const conversationIdRef = useRef<string | null>(null);
  const loadGenerationRef = useRef(0);
  const liveStartedMessageCountRef = useRef(0);
  const liveTurnRef = useRef<LiveConversationTurn | null>(null);
  liveTurnRef.current = liveTurn;
  const finishedLiveTurnsRef = useRef<LiveConversationTurn[]>([]);
  finishedLiveTurnsRef.current = finishedLiveTurns;
  const overlayQueueRef = useRef<Array<{ agentId: string; turnId: string; event: unknown }>>([]);
  const pendingPostRef = useRef<{ key: string; text: string } | null>(null);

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
    for (const candidate of agents) {
      if (selected.has(candidate.id)) continue;
      if (!candidate.name.toLowerCase().replace(/\s+/g, "_").startsWith(mentionQuery)) continue;
      options.push({
        kind: "agent",
        id: candidate.id,
        agent: candidate,
        name: candidate.name,
        description: candidate.description || "Custom agent",
      });
      if (options.length >= 7) break;
    }
    return options;
  }, [agents, memberCount, mentionQuery, selectedMentions]);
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
          isMessageSentEvent(event) &&
          event.payload.kind === "reply",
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
  const agentIsWorking = sending
    || hasWorkingPeerTask
    || Boolean(liveTurn && !liveTurn.endTime)
    || waitReasonIsWorking(view?.wait_reason);

  const deliveryStatus = useCallback(
    (messageId?: string, completedLabel = "Completed") => {
      if (!messageId || !view) return null;
      const event = [...view.messaging.events]
        .reverse()
        .find(
          (candidate) =>
            candidate.message_id === messageId && isTaskEvent(candidate),
        );
      if (!event || !isTaskEvent(event)) return null;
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
    [view],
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
    liveStartedMessageCountRef.current = 0;
    conversationIdRef.current = null;
    void loadConversation();
    return () => {
      loadGenerationRef.current += 1;
    };
  }, [loadConversation]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let mounted = true;
    void listen<AgentConversationApproval>("agent-conversation-approval", (event) => {
      if (!mounted || event.payload.conversation_id !== conversationIdRef.current) return;
      setPendingApprovals((current) => {
        if (event.payload.event_type === "resolved") {
          return current.filter((approval) => approval.prompt_id !== event.payload.prompt_id);
        }
        return event.payload.event_type === "required" ? [
          ...current.filter((approval) => approval.prompt_id !== event.payload.prompt_id),
          event.payload,
        ] : current;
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

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let mounted = true;
    void listen<{
      conversation_id: string;
      agent_id: string;
      turn_id: string;
      event: unknown;
    }>("agent-conversation-event", (event) => {
      if (!mounted || event.payload.conversation_id !== conversationIdRef.current) return;
      const incoming = {
        agentId: event.payload.agent_id,
        turnId: event.payload.turn_id,
        event: event.payload.event,
      };
      const current = liveTurnRef.current;
      const reduced = applyOverlayEvent(
        { live: current, parked: finishedLiveTurnsRef.current, queued: overlayQueueRef.current },
        incoming,
      );
      overlayQueueRef.current = reduced.queued;
      finishedLiveTurnsRef.current = reduced.parked;
      liveTurnRef.current = reduced.live;
      setFinishedLiveTurns(reduced.parked);
      setLiveTurn(reduced.live);
    }).then((dispose) => {
      if (mounted) unlisten = dispose;
      else dispose();
    });
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!view) return;
    let cancelled = false;
    let refreshing = false;
    const refresh = async () => {
      if (refreshing) return;
      refreshing = true;
      try {
        const openId = channelId ?? conversationIdRef.current ?? view.conversation.id;
        const result = await invoke<AgentConversationView>("open_agent_channel", {
          channelId: openId,
        });
        if (cancelled) return;
        conversationIdRef.current = result.conversation.id;
        setPendingApprovals(result.approvals ?? []);
        setView((current) => {
          if (
            current &&
            current.messaging.next_sequence === result.messaging.next_sequence &&
            current.session.messages.length === result.session.messages.length &&
            (current.entries?.length ?? 0) === (result.entries?.length ?? 0)
          ) {
            return current;
          }
          window.dispatchEvent(new Event("agent-conversations-changed"));
          return result;
        });
      } catch {
        // Sending remains durable even if a transient refresh fails. The next
        // poll (or reopening the conversation) reconstructs the latest view.
      } finally {
        refreshing = false;
      }
    };
    const timer = window.setInterval(() => void refresh(), 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [channelId, view?.conversation.id]);

  useEffect(() => {
    if ((sending || hasWorkingPeerTask) && !liveTurn) {
      liveStartedMessageCountRef.current = view?.session.messages.length ?? 0;
      setLiveTurn(createLiveTurn("pending"));
    }
  }, [hasWorkingPeerTask, liveTurn, sending, view?.session.messages.length]);

  useEffect(() => {
    historyRef.current?.scrollTo({ top: historyRef.current.scrollHeight, behavior: "smooth" });
  }, [liveTurn, sending, view?.pending_messages?.length, view?.session.messages.length]);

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

  const runIsActive = Boolean(
    view?.active_run && !["completed", "completed_with_errors", "failed", "cancelled", "interrupted"].includes(view.active_run.run.status),
  ) || (view?.queued_runs?.length ?? 0) > 0;
  const showStop = runIsActive || waitReasonIsWorking(view?.wait_reason) || agentIsWorking;

  useEffect(() => {
    if (sending || !shouldClearLiveTurn({ liveTurn, runActive: runIsActive })) return;
    overlayQueueRef.current = [];
    finishedLiveTurnsRef.current = [];
    liveTurnRef.current = null;
    setLiveTurn(null);
    setFinishedLiveTurns([]);
  }, [liveTurn, runIsActive, sending]);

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
  const showPendingUser =
    Boolean(pendingUserMessage) && pendingUserMessage !== trailingUser;
  const extraPendingMessages = (view?.pending_messages ?? []).filter((message) => {
    if (showPendingUser && message.content === pendingUserMessage) return false;
    return message.content !== trailingUser;
  });
  const placedReplies = useMemo(
    () => placeOutboundReplyReceipts(conversationItems, outboundReplyEvents),
    [conversationItems, outboundReplyEvents],
  );
  const showLiveTurn = liveTurn != null;
  const visibleFinishedLiveTurns = useMemo(
    () => parkedTurnsStillNeeded(finishedLiveTurns, conversationItems),
    [finishedLiveTurns, conversationItems],
  );
  const liveReplyReceipts = showLiveTurn ? placedReplies.leftover : [];
  const historyLeftoverReceipts = showLiveTurn ? [] : placedReplies.leftover;

  const send = useCallback(async () => {
    const text = input.trim();
    if (!text || !view || sending) return;
    const mentions = resolveChannelMentions(text, selectedMentions, agents, memberIds);
    const members = view.channel?.members;
    for (const mentioned of mentions) {
      if (members && !members.some((member) => member.agent_id === mentioned.agent_id)) {
        const name =
          agents.find((candidate) => candidate.id === mentioned.agent_id)?.name ?? mentioned.agent_id;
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

  const respondToApproval = useCallback(async (
    approval: AgentConversationApprovalRequired,
    choice: string,
  ) => {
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
      setResolvingApprovals((current) => {
        const next = { ...current };
        delete next[approvalKey];
        return next;
      });
      setError(String(reason));
    }
  }, []);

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
    const turn = run?.turns.find((item) => item.status === "interrupted" || item.status === "failed");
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
    (view?.channel
      ? channelDisplayTitle(view.channel, agentsById)
      : "") || agent.name;
  const currentSpeakerId = view?.active_run?.run.current_speaker || undefined;
  const currentSpeaker = currentSpeakerId
    ? agentsById.get(currentSpeakerId)?.name
    : undefined;
  const workStatus = channelWorkStatus(
    view?.active_run?.turns ?? [],
    (id) => agentsById.get(id)?.name || id,
    currentSpeakerId,
  );
  const headerStatus =
    waitLabel && waitLabel !== "Waiting for agent"
      ? waitLabel
      : workStatus
        ?? waitLabel
        ?? (currentSpeaker ? `${currentSpeaker} is speaking` : agentIsWorking ? "Working" : "Ready");
  const headerMeta = memberCount > 1
    ? `${memberCount} members`
    : (agent.model || "Default model");
  const queueDepth = view?.queued_runs?.length ?? 0;
  const passFold = foldPassedTurns(view?.active_run?.turns ?? []);
  const runOutcome = view?.active_run?.outcome;
  const hasHistory =
    (view?.entries?.length ?? 0) > 0 || (view?.session.messages.length ?? 0) > 0;
  const speakerName = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.name) || agent.name;
  const speakerColor = (agentId?: string) =>
    (agentId && agentsById.get(agentId)?.color) || agent.color;

  useEffect(() => {
    const node = historyRef.current;
    if (!node || !view?.entries?.length || !document.hasFocus()) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 96;
    if (!atBottom) return;
    const sequence = Math.max(...view.entries.map((entry) => entry.sequence));
    void invoke("mark_channel_read", {
      channelId: view.conversation.id,
      sequence,
    }).catch(() => undefined);
  }, [view?.conversation.id, view?.entries]);

  return (
    <div
      className="agent-conversation"
      style={{ "--current-agent-color": agent.color || "var(--accent)" } as React.CSSProperties}
    >
      <header className="agent-conversation-header">
        <div className="agent-conversation-identity">
          <span className={`agent-conversation-avatar${agentIsWorking ? " working" : ""}`}>
            <BotIcon size={18} />
            <span className={`agent-presence-dot${agentIsWorking ? " working" : ""}`} />
          </span>
          <span>
            <strong>{headerTitle}</strong>
            <small>
              <span className={`agent-contact-status${agentIsWorking || waitLabel ? " working" : ""}`}>
                {headerStatus}
              </span>
              <span aria-hidden="true"> · </span>
              {headerMeta}
            </small>
          </span>
        </div>
        <div className="agent-conversation-header-actions">
          {memberCount > 1 && view?.channel ? (
            <button
              className="agent-conversation-settings"
              onClick={() => setSettingsOpen(true)}
              title="Channel settings"
            >
              <SettingsIcon size={16} />
              <span>Settings</span>
            </button>
          ) : onOpenAgentSettings ? (
            <button
              className="agent-conversation-settings"
              onClick={onOpenAgentSettings}
              title={`Configure ${agent.name}`}
            >
              <SettingsIcon size={16} />
              <span>Settings</span>
            </button>
          ) : null}
        </div>
      </header>

      <div className="agent-conversation-history" ref={historyRef}>
        {loading && (
          <div className="agent-conversation-state">
            <LoaderIcon className="animate-spin" size={18} /> Opening {agent.name}…
          </div>
        )}
        {!loading && !hasHistory && !(view?.pending_messages?.length) && !pendingUserMessage && (
          <div className="agent-conversation-empty">
            <span className="agent-conversation-empty-avatar">
              <BotIcon size={26} />
              <span />
            </span>
            <h2>{memberCount > 1 ? headerTitle : `Message ${agent.name}`}</h2>
            <p>
              {memberCount > 1
                ? "Talk to the room. Anyone who has something useful to add can reply. Use @ if you want a specific person."
                : "Work directly with this agent. Use @ to bring someone else into this channel."}
            </p>
            <div className="agent-starter-grid">
              <button onClick={() => setInput("What can we do from here?")}>
                <SparklesIcon size={14} /> What can we do?
              </button>
              <button onClick={() => setInput("Investigate the current task and report what you find.")}>
                <MessageSquareIcon size={14} /> Start an investigation
              </button>
            </div>
          </div>
        )}
        {conversationItems.map((item) => {
          if (overlayHidesTimelineTurn(item, liveTurn, view?.active_run?.run.id)) {
            return null;
          }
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
              <div className="agent-conversation-user-group" key={item.key}>
                <div className="message-row user-row">
                  <div className="user-msg">{item.message.content}</div>
                </div>
                {metadata?.direction === "outbound_request" && (
                  <div className={`agent-delivery-card${status?.startsWith("Failed") || status?.startsWith("Needs") ? " error" : ""}`}>
                    {metadata.priority ? <ZapIcon size={12} /> : <CheckCircleIcon size={12} />}
                    <span>{metadata.priority ? "Priority messaged" : "Messaged"} {metadata.to_display_name}</span>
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
          const receipts = placedReplies.byTurnKey.get(item.key) ?? [];
          return (
            <div key={item.key} className="agent-turn-with-receipts">
              <AgentTurnFrame
                name={speakerName(item.agentId)}
                working={false}
                color={speakerColor(item.agentId)}
                error={item.error}
                entry={item.entry}
              />
              {receipts.map((event) => (
                <ReplyReceipt
                  key={`reply-${event.message_id ?? event.payload.to}`}
                  fromName={agent.name}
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
            fromName={agent.name}
            toName={event.payload.to}
            status={deliveryStatus(event.message_id, "Delivered")}
          />
        ))}
        {showPendingUser && pendingUserMessage && (
          <div className="agent-conversation-user-group pending" data-testid="pending-user-message">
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
        {visibleFinishedLiveTurns.map((turn) => (
          <div key={`finished-${turn.turnId}`} className="agent-turn-with-receipts">
            <AgentTurnFrame
              name={speakerName(turn.agentId)}
              working={false}
              color={speakerColor(turn.agentId)}
              entry={liveTurnEntry(turn)}
            />
          </div>
        ))}
        {showLiveTurn && liveTurn && (
          <div className="agent-turn-with-receipts">
            <AgentTurnFrame
              name={speakerName(liveTurn.agentId)}
              working={!liveTurn.endTime}
              color={speakerColor(liveTurn.agentId)}
              entry={liveTurnEntry(liveTurn)}
            />
            {liveReplyReceipts.map((event) => (
              <ReplyReceipt
                key={`reply-live-${event.message_id ?? event.payload.to}`}
                fromName={agent.name}
                toName={event.payload.to}
                status={deliveryStatus(event.message_id, "Delivered")}
              />
            ))}
          </div>
        )}
        {pendingApprovals.map((approval) => {
          const approvalKey = `${approval.turn_id}:${approval.prompt_id}`;
          const resolvingChoice = resolvingApprovals[approvalKey];
          return (
          <div className="agent-approval-card" key={approvalKey} aria-busy={Boolean(resolvingChoice)}>
            <div className="agent-approval-header">
              <strong>Approval Required: {approval.tool_name || "tool"}</strong>
              {approval.danger_level && (
                <span className={`danger-badge danger-${approval.danger_level}`}>
                  {approval.danger_level}
                </span>
              )}
            </div>
            <p>{approval.explanation || `${agent.name} wants to use a tool.`}</p>
            <pre>{typeof approval.tool_input === "string"
              ? approval.tool_input
              : JSON.stringify(approval.tool_input ?? {}, null, 2)}</pre>
            <div className="agent-approval-actions">
              <button className="btn-deny" disabled={Boolean(resolvingChoice)} aria-pressed={resolvingChoice === "deny"} onClick={() => void respondToApproval(approval, "deny")}>Deny Once</button>
              <button className="btn-allow" disabled={Boolean(resolvingChoice)} aria-pressed={resolvingChoice === "allow_once"} onClick={() => void respondToApproval(approval, "allow_once")}>Allow Once</button>
              <button className="btn-allow" disabled={Boolean(resolvingChoice)} aria-pressed={resolvingChoice === "allow_session"} onClick={() => void respondToApproval(approval, "allow_session")}>Allow for this run</button>
            </div>
            {resolvingChoice && <small className="agent-approval-resolving">Applying your choice…</small>}
          </div>
          );
        })}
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
        {(view?.queued_runs ?? []).map((queued) => (
          <div className="agent-channel-system" key={queued.run_id}>
            Queued #{queued.queue_position + 1}
            {queued.speaker_plan_snapshot?.agent_ids?.length
              ? ` · ${queued.speaker_plan_snapshot.agent_ids.length} speakers`
              : ""}
          </div>
        ))}
        {view?.wait_reason === "run_failed" && (
          <div className="agent-channel-system">
            <button type="button" className="agent-retry-turn" onClick={() => void retryInterrupted()}>
              Retry interrupted turn
            </button>
          </div>
        )}
      </div>

      <div className="agent-conversation-composer">
        {error && <div className="agent-conversation-error"><AlertTriangleIcon size={13} /> {error}</div>}
        <div className="agent-conversation-input-wrap">
          {mentionPickerOpen && (
            <div className="agent-conversation-mentions" role="listbox" aria-label="Mention">
              <div className="agent-mentions-heading">Mention</div>
              {mentionOptions.map((option, index) => (
                <button
                  key={option.id}
                  type="button"
                  role="option"
                  aria-selected={index === mentionIndex}
                  className={index === mentionIndex ? "selected" : undefined}
                  onMouseEnter={() => setMentionIndex(index)}
                  onClick={() => insertMention(option)}
                >
                  {option.kind === "all" ? (
                    <span className="agent-mention-avatar"><UsersIcon size={13} /></span>
                  ) : (
                    <span
                      className="agent-mention-avatar"
                      style={{ "--mention-color": option.agent.color || "var(--accent)" } as React.CSSProperties}
                    ><BotIcon size={13} /></span>
                  )}
                  <span>{option.name}</span>
                  <small>{option.description}</small>
                </button>
              ))}
            </div>
          )}
          {selectedMentions.length > 0 && (
            <div className="agent-selected-mentions">
              {selectedMentions.map((mention) => {
                const mentionedAgent = agentsById.get(mention.agent_id);
                return (
                  <span key={mention.agent_id}>
                    <BotIcon size={11} /> {mentionedAgent?.name || mention.token.slice(1)}
                    <button onClick={() => removeMention(mention)} aria-label={`Remove ${mentionedAgent?.name || mention.token}`}>
                      <XIcon size={11} />
                    </button>
                  </span>
                );
              })}
            </div>
          )}
          <textarea
            value={input}
            onChange={(event) => setInput(event.target.value)}
            onKeyDown={onKeyDown}
            placeholder={
              memberCount > 1
                ? "Message the channel… @all or @name"
                : `Message ${agent.name}… Use @ to bring someone in`
            }
            rows={2}
            disabled={loading}
          />
          <div className="agent-composer-footer">
            <span>
              Enter to send · Shift + Enter for new line
              {queueDepth > 0 ? ` · ${queueDepth} queued` : ""}
            </span>
            <div className="agent-composer-actions">
              {showStop && (
                <button
                  className="agent-conversation-send stop"
                  onClick={() => void stopRun()}
                  disabled={loading}
                  aria-label="Stop run"
                  type="button"
                >
                  <StopCircleIcon size={15} />
                </button>
              )}
              <button
                className="agent-conversation-send"
                onClick={() => void send()}
                disabled={!input.trim() || loading}
                aria-label="Send message"
                type="button"
              >
                {sending
                  ? <LoaderIcon className="animate-spin" size={15} />
                  : <SendIcon size={15} />}
              </button>
            </div>
          </div>
        </div>
      {view?.channel && (
        <ChannelSettingsModal
          isOpen={settingsOpen}
          channel={view.channel}
          agents={agents}
          onClose={() => setSettingsOpen(false)}
          onUpdated={(channel) => {
            setView((current) => (current ? { ...current, channel } : current));
            window.dispatchEvent(new Event("agent-conversations-changed"));
          }}
        />
      )}
      {dialogElement}
      </div>
    </div>
  );
}
