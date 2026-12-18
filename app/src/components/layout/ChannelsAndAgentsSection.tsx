import {
  lazy,
  memo,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useSelector } from "react-redux";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import ChevronRightIcon from "lucide-react/dist/esm/icons/chevron-right.mjs";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import type { RootState } from "../../store";
import { useAppDispatch } from "../../hooks/useAppDispatch";
import {
  fetchAgents,
  setSelectedAgent,
  setSelectedChannel,
} from "../../features/agents/agentSlice";
import type {
  AgentConversationView,
  ChannelListItem,
  ChannelListPage,
} from "../../features/agents/types";
import { channelDisplayTitle } from "../agents/channelHelpers";
import { cleanSidebarPreview, shortModelLabel } from "../agents/agentIdentity";
import { AgentMonogram, ChannelMark } from "../agents/AgentAvatar";
import type { AppView } from "./Sidebar";

const NewAgentModal = lazy(() =>
  import("../ui/NewAgentModal").then((m) => ({ default: m.NewAgentModal })),
);
const NewChannelModal = lazy(() =>
  import("../ui/NewChannelModal").then((m) => ({ default: m.NewChannelModal })),
);

function parseActivityTimestamp(iso?: string | null): number {
  if (!iso) return 0;
  const ts = Date.parse(iso);
  return Number.isFinite(ts) ? ts : 0;
}

function channelsListSignature(items: ChannelListItem[]): string {
  return items
    .map(
      (item) =>
        `${item.channel_id}:${item.last_activity_at}:${item.unread_count}:${item.run_state}:${item.queue_depth}:${item.needs_user_action}:${item.last_entry_preview}:${item.title}:${item.lead_agent_id}:${item.is_direct ? 1 : 0}:${item.member_previews.join(",")}`,
    )
    .join("|");
}

function formatRelativeTime(iso: string, now = Date.now()): string {
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return "";
  const delta = Math.max(0, now - then);
  if (delta < 60_000) return "just now";
  if (delta < 3_600_000) return `${Math.floor(delta / 60_000)}m`;
  if (delta < 86_400_000) return `${Math.floor(delta / 3_600_000)}h`;
  return `${Math.floor(delta / 86_400_000)}d`;
}

export const ChannelsAndAgentsSection = memo(function ChannelsAndAgentsSection({
  collapsed,
  activeProjectId,
  activeView,
  onNavigate,
}: {
  collapsed: boolean;
  activeProjectId: string | null;
  activeView: AppView;
  onNavigate?: (view: AppView) => void;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const agents = useSelector((state: RootState) => state.agents.agents);
  const selectedAgentId = useSelector((state: RootState) => state.agents.selectedAgentId);
  const selectedChannelId = useSelector((state: RootState) => state.agents.selectedChannelId);

  const [channelsCollapsed, setChannelsCollapsed] = useState(false);
  const [agentsCollapsed, setAgentsCollapsed] = useState(false);
  const [newAgentOpen, setNewAgentOpen] = useState(false);
  const [newChannelOpen, setNewChannelOpen] = useState(false);
  const [channels, setChannels] = useState<ChannelListItem[]>([]);
  const [channelsDegraded, setChannelsDegraded] = useState(false);
  const channelRefreshInFlight = useRef(false);
  const pendingChannelRefresh = useRef(false);
  const lastChannelsSignatureRef = useRef<string>("");
  const activeProjectIdRef = useRef(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const channelRequestSeqRef = useRef(0);

  const refreshChannels = useCallback(async () => {
    if (channelRefreshInFlight.current) {
      pendingChannelRefresh.current = true;
      return;
    }
    channelRefreshInFlight.current = true;
    const requestedProject = activeProjectIdRef.current ?? "__adhoc_chat__";
    const reqSeq = ++channelRequestSeqRef.current;
    try {
      const page = await invoke<ChannelListPage>("list_channels", {
        projectId: requestedProject,
      });
      const currentProject = activeProjectIdRef.current ?? "__adhoc_chat__";
      if (reqSeq !== channelRequestSeqRef.current || currentProject !== requestedProject) {
        return;
      }
      const nextSig = channelsListSignature(page.items);
      if (nextSig !== lastChannelsSignatureRef.current) {
        lastChannelsSignatureRef.current = nextSig;
        setChannels(page.items);
      }
      setChannelsDegraded(false);
    } catch {
      if (reqSeq === channelRequestSeqRef.current) {
        setChannelsDegraded(true);
      }
    } finally {
      channelRefreshInFlight.current = false;
      if (pendingChannelRefresh.current) {
        pendingChannelRefresh.current = false;
        void refreshChannels();
      }
    }
  }, []);

  const bothSectionsCollapsed = channelsCollapsed && agentsCollapsed;

  // Reset cached signature and re-fetch immediately when activeProjectId changes.
  const prevProjectIdRef = useRef(activeProjectId);
  useEffect(() => {
    if (prevProjectIdRef.current === activeProjectId) return;
    prevProjectIdRef.current = activeProjectId;
    lastChannelsSignatureRef.current = "";
    channelRequestSeqRef.current += 1;
    if (!collapsed && !bothSectionsCollapsed) {
      void refreshChannels();
    }
  }, [activeProjectId, bothSectionsCollapsed, collapsed, refreshChannels]);

  const openChannel = useCallback(
    (channel: { channel_id?: string; id?: string; lead_agent_id: string }) => {
      dispatch(setSelectedChannel(channel.channel_id ?? channel.id ?? null));
      dispatch(setSelectedAgent(channel.lead_agent_id));
      onNavigate?.("agents");
    },
    [dispatch, onNavigate],
  );

  const openLatestDirect = useCallback(
    async (agentId: string) => {
      const view = await invoke<AgentConversationView>("open_agent_conversation", {
        agentId,
        projectId: activeProjectId ?? "__adhoc_chat__",
      });
      dispatch(setSelectedAgent(agentId));
      dispatch(setSelectedChannel(view.conversation.id));
      onNavigate?.("agents");
      void refreshChannels();
    },
    [activeProjectId, dispatch, onNavigate, refreshChannels],
  );

  const openAgentSettings = useCallback(
    (agentId: string) => {
      dispatch(setSelectedChannel(null));
      dispatch(setSelectedAgent(agentId));
      onNavigate?.("agents");
    },
    [dispatch, onNavigate],
  );

  // Event-driven channel list refresh via Rust-emitted `channel-list-updated`
  // (zero background polling when idle).
  useEffect(() => {
    if (collapsed || bothSectionsCollapsed) return;
    void refreshChannels();
    let disposed = false;
    let unlisten: (() => void) | null = null;
    let debounceTimer: ReturnType<typeof setTimeout> | null = null;
    const scheduleRefresh = () => {
      if (disposed || debounceTimer !== null) return;
      debounceTimer = setTimeout(() => {
        debounceTimer = null;
        if (!disposed) void refreshChannels();
      }, 120);
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") {
        void refreshChannels();
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    void listen("channel-list-updated", scheduleRefresh)
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      document.removeEventListener("visibilitychange", onVisibility);
      if (debounceTimer !== null) clearTimeout(debounceTimer);
      unlisten?.();
    };
  }, [collapsed, bothSectionsCollapsed, refreshChannels]);

  const agentsById = useMemo(
    () => new Map(agents.map((agent) => [agent.id, agent])),
    [agents],
  );

  const teamChannels = useMemo(
    () => channels.filter((c) => !c.is_direct),
    [channels],
  );

  const directChannelByAgentId = useMemo(() => {
    const map = new Map<string, ChannelListItem>();
    for (const c of channels) {
      if (!c.is_direct) continue;
      const existing = map.get(c.lead_agent_id);
      if (!existing || (c.last_activity_at || "") > (existing.last_activity_at || "")) {
        map.set(c.lead_agent_id, c);
      }
    }
    return map;
  }, [channels]);

  const sortedAgents = useMemo(() => {
    return [...agents].sort((a, b) => {
      const ca = directChannelByAgentId.get(a.id);
      const cb = directChannelByAgentId.get(b.id);
      const ta = parseActivityTimestamp(ca?.last_activity_at);
      const tb = parseActivityTimestamp(cb?.last_activity_at);
      if (tb !== ta) return tb - ta;
      return a.name.localeCompare(b.name) || a.id.localeCompare(b.id);
    });
  }, [agents, directChannelByAgentId]);

  const nowMs = Date.now();

  return (
    <>
      <div className="agent-swarm-group">
        <div className={`projects-section ${channelsCollapsed ? "section-collapsed" : ""}`}>
          <div
            className="projects-header"
            role="button"
            tabIndex={0}
            aria-expanded={!channelsCollapsed}
            onClick={() => setChannelsCollapsed((value) => !value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                setChannelsCollapsed((value) => !value);
              }
            }}
          >
            <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
              {channelsCollapsed ? (
                <ChevronRightIcon size={12} style={{ opacity: 0.7 }} />
              ) : (
                <ChevronDownIcon size={12} style={{ opacity: 0.7 }} />
              )}
              {t("sidebar.channels")}
              {teamChannels.length > 0 && (
                <span className="sidebar-section-count">{teamChannels.length}</span>
              )}
            </span>
            <button
              type="button"
              className="icon-btn"
              onClick={(event) => {
                event.stopPropagation();
                setNewChannelOpen(true);
              }}
              title={t("sidebar.actions.newChannel")}
              aria-label={t("sidebar.actions.newChannel")}
            >
              <PlusIcon size={13} />
            </button>
          </div>
          {!channelsCollapsed && (
            <div className="projects-list">
              {channelsDegraded && channels.length > 0 && (
                <div style={{ padding: "4px 16px", color: "var(--warning)", fontSize: "11px" }}>
                  {t("sidebar.channelsDegraded")}
                </div>
              )}
              {teamChannels.length === 0 ? (
                <div className="sidebar-section-empty">
                  {t("sidebar.noChannels")}
                </div>
              ) : (
                teamChannels.map((channel) => {
                  const title = channelDisplayTitle(channel, agentsById);
                  const cleaned = channel.last_entry_preview
                    ? cleanSidebarPreview(channel.last_entry_preview)
                    : "";
                  const rel = channel.last_activity_at
                    ? formatRelativeTime(channel.last_activity_at, nowMs)
                    : "";
                  const subtitle = channel.needs_user_action
                    ? t("sidebar.needsAction")
                    : channel.unread_count > 0
                      ? t("sidebar.agentNewMessage")
                      : cleaned || `${Math.max(channel.member_previews.length, 2)} members`;
                  const isActive =
                    activeView === "agents" && selectedChannelId === channel.channel_id;
                  return (
                    <button
                      type="button"
                      key={channel.channel_id}
                      className={`sidebar-agent-contact ${isActive ? "active" : ""}`}
                      onClick={() => openChannel(channel)}
                      aria-current={isActive ? "page" : undefined}
                      aria-label={`${t("sidebar.openChannel")} ${title}`}
                    >
                      <ChannelMark size="sm" />
                      <span className="sidebar-agent-contact-copy">
                        <span className="sidebar-agent-contact-top">
                          <span className="sidebar-agent-contact-name">{title}</span>
                          {rel && <span className="sidebar-agent-contact-time">{rel}</span>}
                        </span>
                        <span className="sidebar-agent-contact-state">{subtitle}</span>
                      </span>
                      {channel.unread_count > 0 && (
                        <span className="sidebar-agent-unread">{channel.unread_count}</span>
                      )}
                      {channel.queue_depth > 0 && channel.unread_count === 0 && (
                        <span className="sidebar-agent-unread">{channel.queue_depth}</span>
                      )}
                    </button>
                  );
                })
              )}
            </div>
          )}
        </div>

        <div className={`projects-section ${agentsCollapsed ? "section-collapsed" : ""}`}>
          <div
            className="projects-header"
            role="button"
            tabIndex={0}
            aria-expanded={!agentsCollapsed}
            onClick={() => setAgentsCollapsed((value) => !value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                setAgentsCollapsed((value) => !value);
              }
            }}
          >
            <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
              {agentsCollapsed ? (
                <ChevronRightIcon size={12} style={{ opacity: 0.7 }} />
              ) : (
                <ChevronDownIcon size={12} style={{ opacity: 0.7 }} />
              )}
              {t("sidebar.agents")}
              {sortedAgents.length > 0 && (
                <span className="sidebar-section-count">{sortedAgents.length}</span>
              )}
            </span>
            <button
              type="button"
              className="icon-btn"
              onClick={(event) => {
                event.stopPropagation();
                setNewAgentOpen(true);
              }}
              title={t("sidebar.actions.newAgent")}
              aria-label={t("sidebar.actions.newAgent")}
            >
              <PlusIcon size={13} />
            </button>
          </div>
          {!agentsCollapsed && (
            <div className="projects-list">
              {sortedAgents.length === 0 ? (
                <div className="sidebar-section-empty">{t("sidebar.noAgents")}</div>
              ) : (
                sortedAgents.map((agent) => {
                  const direct = directChannelByAgentId.get(agent.id);
                  const cleaned = direct?.last_entry_preview
                    ? cleanSidebarPreview(direct.last_entry_preview)
                    : "";
                  const rel = direct?.last_activity_at
                    ? formatRelativeTime(direct.last_activity_at, nowMs)
                    : "";
                  const subtitle = direct?.needs_user_action
                    ? t("sidebar.needsAction")
                    : direct && direct.unread_count > 0
                      ? t("sidebar.agentNewMessage")
                      : cleaned ||
                        agent.description?.trim() ||
                        shortModelLabel(agent.model);
                  const isChatActive =
                    activeView === "agents" &&
                    Boolean(direct) &&
                    selectedChannelId === direct?.channel_id;
                  const isSettingsActive =
                    activeView === "agents" &&
                    !selectedChannelId &&
                    selectedAgentId === agent.id;
                  const isActive = isChatActive || isSettingsActive;
                  const badgeCount = direct
                    ? direct.unread_count > 0
                      ? direct.unread_count
                      : direct.queue_depth
                    : 0;
                  return (
                    <div
                      key={agent.id}
                      className={`sidebar-agent-row ${isActive ? "active" : ""}`}
                    >
                      <button
                        type="button"
                        className="sidebar-agent-row-main"
                        aria-current={isActive ? "page" : undefined}
                        onClick={() => {
                          if (direct) {
                            openChannel(direct);
                          } else {
                            void openLatestDirect(agent.id);
                          }
                        }}
                        aria-label={`${t("sidebar.openAgentChat")} ${agent.name}`}
                      >
                        <AgentMonogram name={agent.name} color={agent.color} size="sm" />
                        <span className="sidebar-agent-contact-copy">
                          <span className="sidebar-agent-contact-top">
                            <span className="sidebar-agent-contact-name">{agent.name}</span>
                            {rel && <span className="sidebar-agent-contact-time">{rel}</span>}
                          </span>
                          <span className="sidebar-agent-contact-state">{subtitle}</span>
                        </span>
                        {badgeCount > 0 && (
                          <span className="sidebar-agent-unread">{badgeCount}</span>
                        )}
                      </button>
                      <button
                        type="button"
                        className="sidebar-agent-settings-btn"
                        onClick={() => openAgentSettings(agent.id)}
                        aria-label={`${t("sidebar.configureAgent")} ${agent.name}`}
                        title={`${t("sidebar.configureAgent")} ${agent.name}`}
                      >
                        <SettingsIcon size={13} aria-hidden="true" />
                      </button>
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>
      </div>

      {newAgentOpen && (
        <Suspense fallback={null}>
          <NewAgentModal
            isOpen={newAgentOpen}
            onClose={() => setNewAgentOpen(false)}
            editingAgent={null}
            onSaved={(agent) => {
              dispatch(fetchAgents());
              if (agent) {
                void openLatestDirect(agent.id);
              } else {
                dispatch(setSelectedChannel(null));
                onNavigate?.("agents");
              }
            }}
          />
        </Suspense>
      )}
      {newChannelOpen && (
        <Suspense fallback={null}>
          <NewChannelModal
            isOpen={newChannelOpen}
            onClose={() => setNewChannelOpen(false)}
            agents={agents}
            projectId={activeProjectId ?? "__adhoc_chat__"}
            onCreated={(channel) => {
              void refreshChannels();
              openChannel({ channel_id: channel.id, lead_agent_id: channel.lead_agent_id });
            }}
          />
        </Suspense>
      )}
    </>
  );
});
