import {
  lazy,
  memo,
  Suspense,
  useState,
  useCallback,
  useRef,
  useEffect,
  useMemo,
} from "react";
import { useSelector } from "react-redux";
import { open } from "@tauri-apps/plugin-dialog";
import { invoke } from "@tauri-apps/api/core";
import { useTranslation } from "react-i18next";
import { RootState } from "../../store";
import {
  createProject,
  createNewProject,
  fetchProjectSessions,
  deleteProject,
  renameProject,
  setActiveProject,
  setActiveSession,
  createSession,
  deleteSession,
  setProjectPinned,
  setSessionPinned,
  Project,
  SessionMeta,
} from "../../features/project/projectSlice";
import { useAppDispatch } from "../../hooks/useAppDispatch";
import { useConfirmDialog } from "../ui/DialogManager";
import { SessionList } from "./SessionList";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import MessageSquareIcon from "lucide-react/dist/esm/icons/message-square.mjs";
import FolderIcon from "lucide-react/dist/esm/icons/folder.mjs";
import FolderPlusIcon from "lucide-react/dist/esm/icons/folder-plus.mjs";
import FolderOpenIconLucide from "lucide-react/dist/esm/icons/folder-open.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import SmartphoneIcon from "lucide-react/dist/esm/icons/smartphone.mjs";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import WorkflowIcon from "lucide-react/dist/esm/icons/workflow.mjs";
import TrashIcon from "lucide-react/dist/esm/icons/trash.mjs";
import PencilIcon from "lucide-react/dist/esm/icons/pencil.mjs";
import ExternalLinkIcon from "lucide-react/dist/esm/icons/external-link.mjs";
import ChevronRightIcon from "lucide-react/dist/esm/icons/chevron-right.mjs";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import MoreHorizontalIcon from "lucide-react/dist/esm/icons/more-horizontal.mjs";
import ClockIcon from "lucide-react/dist/esm/icons/clock.mjs";
import PinIcon from "lucide-react/dist/esm/icons/pin.mjs";
import PinOffIcon from "lucide-react/dist/esm/icons/pin-off.mjs";
import GitBranchIcon from "lucide-react/dist/esm/icons/git-branch.mjs";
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
import { channelDisplayTitle } from "../agents/channelDisplayTitle";
import { cleanSidebarPreview, shortModelLabel } from "../agents/agentIdentity";
import { AgentMonogram, ChannelMark } from "../agents/AgentAvatar";

const NewProjectDialog = lazy(() =>
  import("../ui/NewProjectDialog").then((m) => ({ default: m.NewProjectDialog })),
);
const NewAgentModal = lazy(() =>
  import("../ui/NewAgentModal").then((m) => ({ default: m.NewAgentModal })),
);
const NewChannelModal = lazy(() =>
  import("../ui/NewChannelModal").then((m) => ({ default: m.NewChannelModal })),
);

const EMPTY_SESSIONS: SessionMeta[] = [];

// Referentially stable per-array cache so filtering unpinned sessions never
// creates new array references for untouched projects across renders.
const unpinnedCache = new WeakMap<SessionMeta[], SessionMeta[]>();
function getUnpinnedSessions(list: SessionMeta[] | undefined): SessionMeta[] {
  if (!list || list.length === 0) return EMPTY_SESSIONS;
  const cached = unpinnedCache.get(list);
  if (cached) return cached;
  let hasPinned = false;
  for (let i = 0; i < list.length; i++) {
    if (list[i].pinned) {
      hasPinned = true;
      break;
    }
  }
  const result = hasPinned ? list.filter((s) => !s.pinned) : list;
  unpinnedCache.set(list, result);
  return result;
}

function parseActivityTimestamp(iso?: string | null): number {
  if (!iso) return 0;
  const ts = Date.parse(iso);
  return Number.isFinite(ts) ? ts : 0;
}

function channelsListSignature(items: ChannelListItem[]): string {
  return items
    .map(
      (item) =>
        `${item.channel_id}:${item.last_activity_at}:${item.unread_count}:${item.run_state}:${item.queue_depth}:${item.needs_user_action}:${item.last_entry_preview}:${item.title}:${item.member_previews.join(",")}`,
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

// ── Context menu hook ────────────────────────────────────────────────

function useContextMenu() {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState({ x: 0, y: 0 });
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    function handleClick(e: MouseEvent) {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    }
    if (open) {
      document.addEventListener("mousedown", handleClick);
      return () => document.removeEventListener("mousedown", handleClick);
    }
  }, [open]);

  return { open, setOpen, pos, setPos, menuRef };
}

// ── Project context menu ─────────────────────────────────────────────

const ProjectContextMenu = memo(function ProjectContextMenu({
  projectId,
  projectName,
  projectPath,
  onDelete,
  onRename,
}: {
  projectId: string;
  projectName: string;
  projectPath: string;
  onDelete: (id: string) => void;
  onRename: (id: string, name: string) => void;
}) {
  const { t } = useTranslation();
  const { open, setOpen, pos, setPos, menuRef } = useContextMenu();

  const handleOpenExplorer = async () => {
    try {
      await invoke("open_in_explorer", { path: projectPath });
    } catch {}
    setOpen(false);
  };

  return (
    <>
      <button
        className="sidebar-context-trigger"
        onClick={(e) => {
          e.stopPropagation();
          setPos({ x: e.clientX, y: e.clientY });
          setOpen(true);
        }}
      >
        <MoreHorizontalIcon size={14} />
      </button>
      {open && (
        <div
          ref={menuRef}
          className="context-menu"
          style={{ left: pos.x, top: pos.y }}
        >
          <div
            className="context-menu-item"
            onClick={(e) => {
              e.stopPropagation();
              onRename(projectId, projectName);
              setOpen(false);
            }}
          >
            <PencilIcon size={13} /> {t("sidebar.actions.rename")}
          </div>
          <div
            className="context-menu-item"
            onClick={(e) => {
              e.stopPropagation();
              handleOpenExplorer();
            }}
          >
            <ExternalLinkIcon size={13} /> {t("sidebar.actions.openInExplorer")}
          </div>
          <div className="context-menu-separator" />
          <div
            className="context-menu-item context-menu-danger"
            onClick={(e) => {
              e.stopPropagation();
              setOpen(false);
              onDelete(projectId);
            }}
          >
            <TrashIcon size={13} /> {t("sidebar.actions.delete")}
          </div>
        </div>
      )}
    </>
  );
});

// ── Isolated Channels & Agents section (polling never touches sessions) ──

const ChannelsAndAgentsSection = memo(function ChannelsAndAgentsSection({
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

  const refreshChannels = useCallback(async () => {
    if (channelRefreshInFlight.current) return;
    channelRefreshInFlight.current = true;
    try {
      const page = await invoke<ChannelListPage>("list_channels", {
        projectId: activeProjectId ?? "__adhoc_chat__",
      });
      setChannels((prev) =>
        channelsListSignature(prev) === channelsListSignature(page.items)
          ? prev
          : page.items,
      );
      setChannelsDegraded(false);
    } catch {
      setChannelsDegraded(true);
    } finally {
      channelRefreshInFlight.current = false;
    }
  }, [activeProjectId]);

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
      window.dispatchEvent(new Event("agent-conversations-changed"));
    },
    [activeProjectId, dispatch, onNavigate],
  );

  const openAgentSettings = useCallback(
    (agentId: string) => {
      dispatch(setSelectedChannel(null));
      dispatch(setSelectedAgent(agentId));
      onNavigate?.("agents");
    },
    [dispatch, onNavigate],
  );

  const bothSectionsCollapsed = channelsCollapsed && agentsCollapsed;
  const hasAnyChannelsOrAgents = agents.length > 0 || channels.length > 0;

  // Pause background channel polling when collapsed; back off to 30s when
  // empty (still updates instantaneously via `agent-conversations-changed`).
  useEffect(() => {
    if (collapsed || bothSectionsCollapsed) return;
    void refreshChannels();
    const refresh = () => void refreshChannels();
    window.addEventListener("agent-conversations-changed", refresh);
    const intervalMs = hasAnyChannelsOrAgents ? 8000 : 30000;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") refresh();
    }, intervalMs);
    return () => {
      window.removeEventListener("agent-conversations-changed", refresh);
      window.clearInterval(timer);
    };
  }, [collapsed, bothSectionsCollapsed, hasAnyChannelsOrAgents, refreshChannels]);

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
              window.dispatchEvent(new Event("agent-conversations-changed"));
              openChannel({ channel_id: channel.id, lead_agent_id: channel.lead_agent_id });
            }}
          />
        </Suspense>
      )}
    </>
  );
});

// ── Memoized ProjectGroup (collapsed projects mount ZERO session DOM) ──

interface ProjectGroupProps {
  project: Project;
  isExpanded: boolean;
  projectSessions: SessionMeta[];
  activeSessionId: string | null;
  processingBySession: Record<string, boolean>;
  unreadBySession: Record<string, number>;
  emptySessionsMessage: string;
  onToggleProject: (projectId: string) => void;
  onToggleProjectPin: (projectId: string, currentlyPinned: boolean) => void;
  onNewSession: (projectId: string, workspaceMode?: "direct" | "isolated") => void;
  onDeleteProject: (projectId: string) => void;
  onRenameProject: (projectId: string, currentName: string) => void;
  onSelectSession: (sessionId: string, projectId: string) => void;
  onDeleteSession: (sessionId: string, projectId: string) => void;
  onTogglePinSession: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
}

const ProjectGroup = memo(function ProjectGroup({
  project,
  isExpanded,
  projectSessions,
  activeSessionId,
  processingBySession,
  unreadBySession,
  emptySessionsMessage,
  onToggleProject,
  onToggleProjectPin,
  onNewSession,
  onDeleteProject,
  onRenameProject,
  onSelectSession,
  onDeleteSession,
  onTogglePinSession,
}: ProjectGroupProps) {
  const { t } = useTranslation();
  const isPinned = Boolean(project.pinned);

  return (
    <div className="project-group">
      <div
        className="sidebar-project-row"
        onClick={() => onToggleProject(project.id)}
      >
        <span className="sidebar-row-content">
          <FolderOpenIcon isOpen={isExpanded} size={15} />
          <span className="sidebar-row-text">{project.name}</span>
        </span>
        <span className="sidebar-row-actions">
          <button
            className="sidebar-context-trigger sidebar-pin-btn"
            onClick={(e) => {
              e.stopPropagation();
              onToggleProjectPin(project.id, isPinned);
            }}
            title={isPinned ? t("sidebar.actions.unpin") : t("sidebar.actions.pin")}
          >
            {isPinned ? <PinOffIcon size={13} /> : <PinIcon size={13} />}
          </button>
          <button
            className="sidebar-context-trigger"
            onClick={(e) => {
              e.stopPropagation();
              onNewSession(project.id, "isolated");
            }}
            title={t("sidebar.actions.newIsolatedSession")}
            aria-label={t("sidebar.actions.newIsolatedSession")}
          >
            <GitBranchIcon size={12} />
          </button>
          <button
            className="sidebar-context-trigger"
            onClick={(e) => {
              e.stopPropagation();
              onNewSession(project.id);
            }}
            title={t("sidebar.actions.newSession")}
          >
            <PlusIcon size={13} />
          </button>
          <ProjectContextMenu
            projectId={project.id}
            projectName={project.name}
            projectPath={project.path}
            onDelete={onDeleteProject}
            onRename={onRenameProject}
          />
        </span>
      </div>

      {isExpanded && (
        <div className="session-list-container expanded">
          <div className="session-list">
            <SessionList
              projectId={project.id}
              sessions={projectSessions}
              activeSessionId={activeSessionId}
              onSelectSession={onSelectSession}
              emptyMessage={emptySessionsMessage}
              processingBySession={processingBySession}
              unreadBySession={unreadBySession}
              onDeleteSession={onDeleteSession}
              onTogglePinSession={onTogglePinSession}
            />
          </div>
        </div>
      )}
    </div>
  );
});

// ── Memoized Pinned single-session wrapper (stable array ref) ────────

const PinnedSessionItem = memo(function PinnedSessionItem({
  session,
  projectId,
  activeSessionId,
  processingBySession,
  unreadBySession,
  onSelectSession,
  onDeleteSession,
  onTogglePinSession,
}: {
  session: SessionMeta;
  projectId: string;
  activeSessionId: string | null;
  processingBySession: Record<string, boolean>;
  unreadBySession: Record<string, number>;
  onSelectSession: (sessionId: string, projectId: string) => void;
  onDeleteSession: (sessionId: string, projectId: string) => void;
  onTogglePinSession: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
}) {
  const singleton = useMemo(() => [session], [session]);
  return (
    <div className="pinned-session-wrap">
      <SessionList
        projectId={projectId}
        sessions={singleton}
        activeSessionId={activeSessionId}
        onSelectSession={onSelectSession}
        emptyMessage=""
        processingBySession={processingBySession}
        unreadBySession={unreadBySession}
        onDeleteSession={onDeleteSession}
        onTogglePinSession={onTogglePinSession}
        paddingLeft="16px"
        initialLimit={1}
      />
    </div>
  );
});

type PinnedItem =
  | { kind: "project"; project: Project; pinnedAtMs: number }
  | { kind: "session"; session: SessionMeta; projectId: string; pinnedAtMs: number };

// ── Sidebar ──────────────────────────────────────────────────────────

export type AppView = "chat" | "agents" | "workflows" | "schedules";

export const Sidebar = memo(function Sidebar({
  activeTab,
  onTabChange,
  onOpenSettings,
  collapsed,
  activeView = "chat",
  onNavigate,
}: {
  activeTab: "code" | "write";
  onTabChange: (tab: "code" | "write") => void;
  onOpenSettings: () => void;
  collapsed: boolean;
  activeView?: AppView;
  onNavigate?: (view: AppView) => void;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const projects = useSelector((state: RootState) => state.project.projects);
  const sessions = useSelector((state: RootState) => state.project.sessions);
  const activeProjectId = useSelector(
    (state: RootState) => state.project.activeProjectId,
  );
  const activeSessionId = useSelector(
    (state: RootState) => state.project.activeSessionId,
  );
  const processingBySession = useSelector(
    (state: RootState) => state.chat.processing,
  );
  const scheduleStats = useSelector(
    (state: RootState) => state.schedules.dashboard?.stats,
  );
  const unreadCronSessions = useSelector(
    (state: RootState) => state.schedules.unreadSessions,
  );
  const [expandedProjects, setExpandedProjects] = useState<Set<string>>(
    () => new Set(),
  );
  const expandedProjectsRef = useRef(expandedProjects);
  expandedProjectsRef.current = expandedProjects;
  const creatingSessionRef = useRef(false);
  const [projectsCollapsed, setProjectsCollapsed] = useState(false);
  const [pinnedCollapsed, setPinnedCollapsed] = useState(false);
  const [chatCollapsed, setChatCollapsed] = useState(false);
  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [creatingProject, setCreatingProject] = useState(false);
  const addMenuRef = useRef<HTMLDivElement>(null);
  const { confirm, prompt, dialogElement } = useConfirmDialog();

  useEffect(() => {
    if (!addMenuOpen) return;
    function handleClick(e: MouseEvent) {
      if (addMenuRef.current && !addMenuRef.current.contains(e.target as Node)) {
        setAddMenuOpen(false);
      }
    }
    document.addEventListener("mousedown", handleClick);
    return () => document.removeEventListener("mousedown", handleClick);
  }, [addMenuOpen]);

  // Auto-expand active project when it changes (and fetch sessions once via TTL dedup).
  const lastAutoExpanded = useRef<string | null>(null);
  useEffect(() => {
    if (activeProjectId && lastAutoExpanded.current !== activeProjectId) {
      lastAutoExpanded.current = activeProjectId;
      if (activeProjectId !== "__adhoc_chat__") {
        setExpandedProjects((prev) => {
          if (prev.has(activeProjectId)) return prev;
          const next = new Set(prev);
          next.add(activeProjectId);
          return next;
        });
      }
      dispatch(fetchProjectSessions(activeProjectId));
    }
  }, [activeProjectId, dispatch]);

  // Fetch default Chat sessions once on mount (deduplicated against activeProjectId effect).
  useEffect(() => {
    dispatch(fetchProjectSessions("__adhoc_chat__"));
  }, [dispatch]);

  const toggleProject = useCallback(
    (projectId: string) => {
      const willExpand = !expandedProjectsRef.current.has(projectId);
      setExpandedProjects((prev) => {
        const next = new Set(prev);
        if (next.has(projectId)) {
          next.delete(projectId);
        } else {
          next.add(projectId);
        }
        return next;
      });
      // Only fetch when expanding (never when collapsing); TTL-deduped in slice.
      if (willExpand) {
        dispatch(fetchProjectSessions(projectId));
      }
    },
    [dispatch],
  );

  const handleOpenFolder = useCallback(async () => {
    const selected = await open({ directory: true, multiple: false });
    if (selected && typeof selected === "string") {
      dispatch(createProject(selected));
    }
  }, [dispatch]);

  const handleCreateNewProject = useCallback(
    async (name: string, path: string) => {
      setCreatingProject(true);
      try {
        await dispatch(createNewProject({ name, path })).unwrap();
        setNewProjectOpen(false);
      } catch {
        // Keep dialog open; error surfaces via project slice if needed
      } finally {
        setCreatingProject(false);
      }
    },
    [dispatch],
  );

  const handleDeleteProject = useCallback(
    async (projectId: string) => {
      const confirmed = await confirm({
        title: t("sidebar.prompts.deleteProjectTitle"),
        message: t("sidebar.prompts.deleteProjectMessage"),
        confirmLabel: t("sidebar.actions.delete"),
        cancelLabel: t("sidebar.actions.cancel"),
        danger: true,
      });
      if (confirmed) {
        dispatch(deleteProject(projectId));
      }
    },
    [dispatch, confirm, t],
  );

  const handleRenameProject = useCallback(
    async (projectId: string, newName: string) => {
      const name = await prompt({
        title: t("sidebar.prompts.renameProjectTitle"),
        message: t("sidebar.prompts.renameProjectMessage"),
        defaultValue: newName,
        confirmLabel: t("sidebar.actions.rename"),
        cancelLabel: t("sidebar.actions.cancel"),
      });
      if (name?.trim())
        dispatch(renameProject({ projectId, newName: name.trim() }));
    },
    [dispatch, prompt, t],
  );

  const handleToggleProjectPin = useCallback(
    (projectId: string, currentlyPinned: boolean) => {
      dispatch(setProjectPinned({ projectId, pinned: !currentlyPinned }));
    },
    [dispatch],
  );

  const handleToggleSessionPin = useCallback(
    (sessionId: string, projectId: string, currentlyPinned: boolean) => {
      dispatch(
        setSessionPinned({
          sessionId,
          projectId,
          pinned: !currentlyPinned,
        }),
      );
    },
    [dispatch],
  );

  const handleNewSession = useCallback(
    async (projectId: string, workspaceMode?: "direct" | "isolated") => {
      if (creatingSessionRef.current) return;
      creatingSessionRef.current = true;
      try {
        await dispatch(
          workspaceMode ? createSession({ projectId, workspaceMode }) : createSession(projectId),
        ).unwrap();
        onNavigate?.("chat");
      } catch (err) {
        if (workspaceMode === "isolated") {
          await confirm({
            title: t("sidebar.actions.newIsolatedSession"),
            message: String(err),
            confirmLabel: "OK",
          });
        }
      } finally {
        creatingSessionRef.current = false;
      }
    },
    [dispatch, onNavigate, confirm, t],
  );

  const handleSelectSession = useCallback(
    (sessionId: string, projectId: string) => {
      dispatch(setActiveProject(projectId));
      dispatch(setActiveSession(sessionId));
      // Always navigate to chat — re-clicking the already-active session does not
      // change activeSessionId, so App's [activeSessionId] effect would not fire.
      onNavigate?.("chat");
    },
    [dispatch, onNavigate],
  );

  const handleDeleteSession = useCallback(
    async (sessionId: string, projectId: string) => {
      const confirmed = await confirm({
        title: t("sidebar.prompts.deleteSessionTitle"),
        message: t("sidebar.prompts.deleteSessionMessage"),
        confirmLabel: t("sidebar.actions.delete"),
        cancelLabel: t("sidebar.actions.cancel"),
        danger: true,
      });
      if (confirmed) {
        dispatch(deleteSession({ sessionId, projectId }));
      }
    },
    [dispatch, confirm, t],
  );

  const unpinnedProjects = useMemo(
    () => projects.filter((p) => p.id !== "__adhoc_chat__" && !p.pinned),
    [projects],
  );

  const pinnedItems = useMemo(() => {
    const items: PinnedItem[] = [];
    for (const project of projects) {
      if (project.id === "__adhoc_chat__") continue;
      if (project.pinned) {
        items.push({
          kind: "project",
          project,
          pinnedAtMs: parseActivityTimestamp(project.pinned_at || project.updated_at),
        });
      }
    }
    for (const [projectId, list] of Object.entries(sessions)) {
      for (const session of list) {
        if (session.pinned) {
          items.push({
            kind: "session",
            session,
            projectId,
            pinnedAtMs: parseActivityTimestamp(session.pinned_at || session.updated_at),
          });
        }
      }
    }
    items.sort((a, b) => {
      const diff = b.pinnedAtMs - a.pinnedAtMs;
      if (diff !== 0) return diff;
      const aId = a.kind === "project" ? a.project.id : a.session.id;
      const bId = b.kind === "project" ? b.project.id : b.session.id;
      return bId.localeCompare(aId);
    });
    return items;
  }, [projects, sessions]);

  const unpinnedChatSessions = useMemo(
    () => getUnpinnedSessions(sessions["__adhoc_chat__"]),
    [sessions],
  );

  const emptySessionsMessage = t("sidebar.projectsSection.emptySessions");
  const noChatsMessage = t("sidebar.projectsSection.noChats");

  return (
    <aside className={`sidebar ${collapsed ? "sidebar-collapsed" : ""}`}>
      {/* Toggle group */}
      <div className="toggle-group">
        <button
          className={`toggle-btn ${activeTab === "code" ? "active" : ""}`}
          onClick={() => {
            onTabChange("code");
            onNavigate?.("chat");
          }}
        >
          <BotIcon size={14} /> {t("sidebar.tabs.code")}
        </button>
        <button
          className={`toggle-btn ${activeTab === "write" ? "active" : ""}`}
          onClick={() => {
            onTabChange("write");
            onNavigate?.("chat");
          }}
        >
          <MessageSquareIcon size={14} /> {t("sidebar.tabs.write")}
        </button>
      </div>

      {/* Quick actions */}
      <div className="sidebar-nav" style={{ marginBottom: "4px" }}>
        <div
          className={`nav-item ${activeView === "workflows" ? "active" : ""}`}
          onClick={() => onNavigate?.("workflows")}
        >
          <WorkflowIcon size={14} /> {t("sidebar.workflows")}
        </div>
        <div
          className={`nav-item ${activeView === "schedules" ? "active" : ""}`}
          role="button"
          tabIndex={0}
          onClick={() => onNavigate?.("schedules")}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onNavigate?.("schedules");
            }
          }}
        >
          <ClockIcon size={14} /> {t("sidebar.nav.scheduleTask")}
          {scheduleStats && (scheduleStats.running_now > 0 || scheduleStats.active_jobs > 0) && (
            <span
              className={`sidebar-schedule-badge ${scheduleStats.running_now > 0 ? "running" : ""}`}
              title={
                scheduleStats.running_now > 0
                  ? `${scheduleStats.running_now} running`
                  : `${scheduleStats.active_jobs} active schedules`
              }
            >
              {scheduleStats.running_now > 0
                ? `${scheduleStats.running_now} running`
                : scheduleStats.active_jobs}
            </span>
          )}
        </div>
        <div
          className="nav-item"
          style={{ opacity: 0.4, cursor: "default" }}
          title={t("sidebar.nav.comingSoon")}
        >
          <MessageSquareIcon size={14} /> {t("sidebar.nav.newRequirement")}
        </div>
      </div>

      <div className="sidebar-scrollable">
        {/* Channels & Agents (isolated memo subtree; polling never re-renders sessions) */}
        <ChannelsAndAgentsSection
          collapsed={collapsed}
          activeProjectId={activeProjectId}
          activeView={activeView}
          onNavigate={onNavigate}
        />

        {/* Pinned section */}
        {pinnedItems.length > 0 && (
          <div className={`projects-section ${pinnedCollapsed ? "section-collapsed" : ""}`}>
            <div
              className="projects-header"
              role="button"
              tabIndex={0}
              aria-expanded={!pinnedCollapsed}
              onClick={() => setPinnedCollapsed((v) => !v)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setPinnedCollapsed((v) => !v);
                }
              }}
            >
              <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                {pinnedCollapsed ? (
                  <ChevronRightIcon size={12} style={{ opacity: 0.7 }} />
                ) : (
                  <ChevronDownIcon size={12} style={{ opacity: 0.7 }} />
                )}
                {t("sidebar.pinned")}
              </span>
            </div>

            {!pinnedCollapsed && (
              <div className="projects-list">
                {pinnedItems.map((item) => {
                  if (item.kind === "project") {
                    const project = item.project;
                    return (
                      <ProjectGroup
                        key={project.id}
                        project={project}
                        isExpanded={expandedProjects.has(project.id)}
                        projectSessions={getUnpinnedSessions(sessions[project.id])}
                        activeSessionId={
                          activeView === "chat" && activeProjectId === project.id
                            ? activeSessionId
                            : null
                        }
                        processingBySession={processingBySession}
                        unreadBySession={unreadCronSessions}
                        emptySessionsMessage={emptySessionsMessage}
                        onToggleProject={toggleProject}
                        onToggleProjectPin={handleToggleProjectPin}
                        onNewSession={handleNewSession}
                        onDeleteProject={handleDeleteProject}
                        onRenameProject={handleRenameProject}
                        onSelectSession={handleSelectSession}
                        onDeleteSession={handleDeleteSession}
                        onTogglePinSession={handleToggleSessionPin}
                      />
                    );
                  }
                  const { session, projectId } = item;
                  return (
                    <PinnedSessionItem
                      key={`pinned-session-${session.id}`}
                      session={session}
                      projectId={projectId}
                      activeSessionId={
                        activeView === "chat" && activeSessionId === session.id
                          ? activeSessionId
                          : null
                      }
                      processingBySession={processingBySession}
                      unreadBySession={unreadCronSessions}
                      onSelectSession={handleSelectSession}
                      onDeleteSession={handleDeleteSession}
                      onTogglePinSession={handleToggleSessionPin}
                    />
                  );
                })}
              </div>
            )}
          </div>
        )}

        {/* Projects list */}
        <div
          className={`projects-section ${projectsCollapsed ? "section-collapsed" : ""}`}
          style={pinnedItems.length > 0 ? { marginTop: "12px" } : undefined}
        >
          <div
            className="projects-header"
            role="button"
            tabIndex={0}
            aria-expanded={!projectsCollapsed}
            onClick={() => setProjectsCollapsed((v) => !v)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                setProjectsCollapsed((v) => !v);
              }
            }}
          >
            <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
              {projectsCollapsed ? (
                <ChevronRightIcon size={12} style={{ opacity: 0.7 }} />
              ) : (
                <ChevronDownIcon size={12} style={{ opacity: 0.7 }} />
              )}
              {t("sidebar.projects")}
            </span>
            <div className="projects-add-wrap" ref={addMenuRef}>
              <button
                className="icon-btn"
                onClick={(e) => {
                  e.stopPropagation();
                  setAddMenuOpen((v) => !v);
                }}
                title={t("sidebar.actions.addProject")}
                aria-haspopup="menu"
                aria-expanded={addMenuOpen}
              >
                <PlusIcon size={13} />
              </button>
              {addMenuOpen && (
                <div
                  className="projects-add-menu"
                  role="menu"
                  onClick={(e) => e.stopPropagation()}
                >
                  <button
                    className="projects-add-menu-item"
                    role="menuitem"
                    onClick={() => {
                      setAddMenuOpen(false);
                      setNewProjectOpen(true);
                    }}
                  >
                    <FolderPlusIcon size={14} />
                    {t("sidebar.actions.newProject")}
                  </button>
                  <button
                    className="projects-add-menu-item"
                    role="menuitem"
                    onClick={() => {
                      setAddMenuOpen(false);
                      handleOpenFolder();
                    }}
                  >
                    <FolderOpenIconLucide size={14} />
                    {t("sidebar.actions.existingProjectFolder")}
                  </button>
                </div>
              )}
            </div>
          </div>

          {!projectsCollapsed && (
            <div className="projects-list">
              {unpinnedProjects.length === 0 && (
                <div
                  style={{ padding: "16px 20px", color: "var(--text-tertiary)", fontSize: "12px" }}
                >
                  {t("sidebar.projectsSection.noProjects")}
                </div>
              )}
              {unpinnedProjects.map((project) => (
                <ProjectGroup
                  key={project.id}
                  project={project}
                  isExpanded={expandedProjects.has(project.id)}
                  projectSessions={getUnpinnedSessions(sessions[project.id])}
                  activeSessionId={
                    activeView === "chat" && activeProjectId === project.id
                      ? activeSessionId
                      : null
                  }
                  processingBySession={processingBySession}
                  unreadBySession={unreadCronSessions}
                  emptySessionsMessage={emptySessionsMessage}
                  onToggleProject={toggleProject}
                  onToggleProjectPin={handleToggleProjectPin}
                  onNewSession={handleNewSession}
                  onDeleteProject={handleDeleteProject}
                  onRenameProject={handleRenameProject}
                  onSelectSession={handleSelectSession}
                  onDeleteSession={handleDeleteSession}
                  onTogglePinSession={handleToggleSessionPin}
                />
              ))}
            </div>
          )}
        </div>

        {/* Chat section */}
        <div
          className={`projects-section ${chatCollapsed ? "section-collapsed" : ""}`}
          style={{ marginTop: "12px" }}
        >
          <div
            className="projects-header"
            role="button"
            tabIndex={0}
            aria-expanded={!chatCollapsed}
            onClick={() => setChatCollapsed((v) => !v)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                setChatCollapsed((v) => !v);
              }
            }}
          >
            <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
              {chatCollapsed ? (
                <ChevronRightIcon size={12} style={{ opacity: 0.7 }} />
              ) : (
                <ChevronDownIcon size={12} style={{ opacity: 0.7 }} />
              )}
              {t("sidebar.chat")}
            </span>
            <button
              className="icon-btn"
              onClick={(e) => {
                e.stopPropagation();
                void handleNewSession("__adhoc_chat__");
              }}
              title={t("sidebar.actions.newChat")}
            >
              <PlusIcon size={13} />
            </button>
          </div>

          {!chatCollapsed && (
            <div className="projects-list">
              <div className="session-list">
                <SessionList
                  projectId="__adhoc_chat__"
                  sessions={unpinnedChatSessions}
                  activeSessionId={
                    activeView === "chat" && activeProjectId === "__adhoc_chat__"
                      ? activeSessionId
                      : null
                  }
                  onSelectSession={handleSelectSession}
                  emptyMessage={noChatsMessage}
                  processingBySession={processingBySession}
                  unreadBySession={unreadCronSessions}
                  onDeleteSession={handleDeleteSession}
                  onTogglePinSession={handleToggleSessionPin}
                  paddingLeft="16px"
                />
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Bottom */}
      <div className="sidebar-bottom">
        <div className="nav-item">
          <SmartphoneIcon size={14} /> {t("sidebar.nav.connectPhone")}
        </div>
        <div
          className="nav-item"
          role="button"
          tabIndex={0}
          onClick={onOpenSettings}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onOpenSettings();
            }
          }}
        >
          <SettingsIcon size={14} /> {t("sidebar.nav.settings")}
        </div>
      </div>

      {newProjectOpen && (
        <Suspense fallback={null}>
          <NewProjectDialog
            open={newProjectOpen}
            onClose={() => setNewProjectOpen(false)}
            onCreate={handleCreateNewProject}
            creating={creatingProject}
          />
        </Suspense>
      )}
      {dialogElement}
    </aside>
  );
});

// ── Folder icon that changes when open/closed ─────────────────────────

const FolderOpenIcon = memo(function FolderOpenIcon({
  isOpen,
  size,
}: {
  isOpen: boolean;
  size: number;
}) {
  if (!isOpen) {
    return <FolderIcon size={size} color="var(--text-tertiary)" />;
  }
  return <FolderOpenIconLucide size={size} color="var(--text-tertiary)" />;
});
