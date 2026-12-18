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
import {
  SessionList,
  SessionRow,
  type SessionRowLabels,
} from "./SessionList";
import {
  SidebarContextMenu,
  type ContextMenuAnchor,
  type SidebarContextMenuItem,
} from "./SidebarContextMenu";
import { ChannelsAndAgentsSection } from "./ChannelsAndAgentsSection";
import { ProjectGroup } from "./ProjectGroup";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import MessageSquareIcon from "lucide-react/dist/esm/icons/message-square.mjs";
import FolderPlusIcon from "lucide-react/dist/esm/icons/folder-plus.mjs";
import FolderOpenIconLucide from "lucide-react/dist/esm/icons/folder-open.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import WorkflowIcon from "lucide-react/dist/esm/icons/workflow.mjs";
import TrashIcon from "lucide-react/dist/esm/icons/trash.mjs";
import PencilIcon from "lucide-react/dist/esm/icons/pencil.mjs";
import ExternalLinkIcon from "lucide-react/dist/esm/icons/external-link.mjs";
import ChevronRightIcon from "lucide-react/dist/esm/icons/chevron-right.mjs";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import ClockIcon from "lucide-react/dist/esm/icons/clock.mjs";

const NewProjectDialog = lazy(() =>
  import("../ui/NewProjectDialog").then((m) => ({ default: m.NewProjectDialog })),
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

// ── Isolated Schedule badge (primitive selectors prevent Sidebar re-renders) ──

const ScheduleNavBadge = memo(function ScheduleNavBadge() {
  const runningNow = useSelector(
    (state: RootState) => state.schedules.dashboard?.stats?.running_now ?? 0,
  );
  const activeJobs = useSelector(
    (state: RootState) => state.schedules.dashboard?.stats?.active_jobs ?? 0,
  );
  if (runningNow <= 0 && activeJobs <= 0) return null;
  return (
    <span
      className={`sidebar-schedule-badge ${runningNow > 0 ? "running" : ""}`}
      title={
        runningNow > 0
          ? `${runningNow} running`
          : `${activeJobs} active schedules`
      }
    >
      {runningNow > 0 ? `${runningNow} running` : activeJobs}
    </span>
  );
});

type PinnedItem =
  | { kind: "project"; project: Project; pinnedAtMs: number }
  | { kind: "session"; session: SessionMeta; projectId: string; pinnedAtMs: number };

// ── Sidebar ──────────────────────────────────────────────────────────

export type AppView = "chat" | "agents" | "workflows" | "schedules";

export const Sidebar = memo(function Sidebar({
  onOpenSettings,
  collapsed,
  activeView = "chat",
  onNavigate,
}: {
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

  // Hoisted single project context menu & single pinned-session context menu
  const [projectMenu, setProjectMenu] = useState<{
    project: Project;
    anchor: ContextMenuAnchor;
  } | null>(null);
  const [pinnedSessionMenu, setPinnedSessionMenu] = useState<{
    sessionId: string;
    projectId: string;
    anchor: ContextMenuAnchor;
  } | null>(null);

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

  const handleOpenProjectMenu = useCallback(
    (project: Project, anchor: ContextMenuAnchor) => {
      setPinnedSessionMenu(null);
      setProjectMenu((prev) =>
        prev?.project.id === project.id ? null : { project, anchor },
      );
    },
    [],
  );

  const handleCloseProjectMenu = useCallback(() => {
    setProjectMenu(null);
  }, []);

  const handleOpenPinnedSessionMenu = useCallback(
    (sessionId: string, projectId: string, anchor: ContextMenuAnchor) => {
      setProjectMenu(null);
      setPinnedSessionMenu((prev) =>
        prev?.sessionId === sessionId ? null : { sessionId, projectId, anchor },
      );
    },
    [],
  );

  const handleClosePinnedSessionMenu = useCallback(() => {
    setPinnedSessionMenu(null);
  }, []);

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
        try {
          await dispatch(deleteSession({ sessionId, projectId })).unwrap();
        } catch (err) {
          console.error("Failed to delete session:", err);
          await confirm({
            title: t("sidebar.prompts.deleteSessionTitle"),
            message: String(err),
            confirmLabel: "OK",
          });
        }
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

  const sessionRowLabels = useMemo<SessionRowLabels>(
    () => ({
      untitled: t("sidebar.projectsSection.untitledSession"),
      pin: t("sidebar.actions.pin"),
      unpin: t("sidebar.actions.unpin"),
      moreActions: t("sidebar.actions.moreActions"),
    }),
    [t],
  );

  const projectMenuItems = useMemo<SidebarContextMenuItem[]>(() => {
    if (!projectMenu) return [];
    const { id, name, path } = projectMenu.project;
    return [
      {
        id: "rename",
        label: t("sidebar.actions.rename"),
        icon: <PencilIcon size={13} aria-hidden="true" />,
        onSelect: () => {
          void handleRenameProject(id, name);
        },
      },
      {
        id: "open-in-explorer",
        label: t("sidebar.actions.openInExplorer"),
        icon: <ExternalLinkIcon size={13} aria-hidden="true" />,
        onSelect: () => {
          void invoke("open_in_explorer", { path }).catch(() => {});
        },
      },
      {
        id: "delete",
        label: t("sidebar.actions.delete"),
        icon: <TrashIcon size={13} aria-hidden="true" />,
        danger: true,
        separatorBefore: true,
        onSelect: () => {
          void handleDeleteProject(id);
        },
      },
    ];
  }, [projectMenu, handleRenameProject, handleDeleteProject, t]);

  const pinnedSessionMenuItems = useMemo<SidebarContextMenuItem[]>(() => {
    if (!pinnedSessionMenu) return [];
    const { sessionId, projectId } = pinnedSessionMenu;
    return [
      {
        id: "delete",
        label: t("sidebar.actions.delete"),
        icon: <TrashIcon size={13} aria-hidden="true" />,
        danger: true,
        onSelect: () => {
          void handleDeleteSession(sessionId, projectId);
        },
      },
    ];
  }, [pinnedSessionMenu, handleDeleteSession, t]);

  const emptySessionsMessage = t("sidebar.projectsSection.emptySessions");
  const noChatsMessage = t("sidebar.projectsSection.noChats");

  return (
    <aside className={`sidebar ${collapsed ? "sidebar-collapsed" : ""}`}>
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
          <ScheduleNavBadge />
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
                        isMenuOpen={projectMenu?.project.id === project.id}
                        projectSessions={getUnpinnedSessions(sessions[project.id])}
                        activeSessionId={
                          activeView === "chat" && activeProjectId === project.id
                            ? activeSessionId
                            : null
                        }
                        emptySessionsMessage={emptySessionsMessage}
                        onToggleProject={toggleProject}
                        onToggleProjectPin={handleToggleProjectPin}
                        onNewSession={handleNewSession}
                        onOpenProjectMenu={handleOpenProjectMenu}
                        onCloseProjectMenu={handleCloseProjectMenu}
                        onSelectSession={handleSelectSession}
                        onDeleteSession={handleDeleteSession}
                        onTogglePinSession={handleToggleSessionPin}
                      />
                    );
                  }
                  const { session, projectId } = item;
                  return (
                    <div key={`pinned-session-${session.id}`} className="pinned-session-wrap">
                      <SessionRow
                        session={session}
                        projectId={projectId}
                        isActive={activeView === "chat" && activeSessionId === session.id}
                        isMenuOpen={pinnedSessionMenu?.sessionId === session.id}
                        labels={sessionRowLabels}
                        hasPinAction={true}
                        onSelect={handleSelectSession}
                        onTogglePin={handleToggleSessionPin}
                        onOpenMenu={handleOpenPinnedSessionMenu}
                        onCloseMenu={handleClosePinnedSessionMenu}
                      />
                    </div>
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
                  isMenuOpen={projectMenu?.project.id === project.id}
                  projectSessions={getUnpinnedSessions(sessions[project.id])}
                  activeSessionId={
                    activeView === "chat" && activeProjectId === project.id
                      ? activeSessionId
                      : null
                  }
                  emptySessionsMessage={emptySessionsMessage}
                  onToggleProject={toggleProject}
                  onToggleProjectPin={handleToggleProjectPin}
                  onNewSession={handleNewSession}
                  onOpenProjectMenu={handleOpenProjectMenu}
                  onCloseProjectMenu={handleCloseProjectMenu}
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

      {/* Single hoisted project context menu (top layer) */}
      {projectMenu && (
        <SidebarContextMenu
          key={`project-${projectMenu.project.id}`}
          anchor={projectMenu.anchor}
          items={projectMenuItems}
          ariaLabel={sessionRowLabels.moreActions}
          onClose={handleCloseProjectMenu}
        />
      )}

      {/* Single hoisted pinned-session context menu (top layer) */}
      {pinnedSessionMenu && (
        <SidebarContextMenu
          key={`pinned-session-${pinnedSessionMenu.sessionId}`}
          anchor={pinnedSessionMenu.anchor}
          items={pinnedSessionMenuItems}
          ariaLabel={sessionRowLabels.moreActions}
          onClose={handleClosePinnedSessionMenu}
        />
      )}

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
