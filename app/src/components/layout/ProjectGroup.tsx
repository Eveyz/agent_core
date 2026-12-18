import { memo, useRef } from "react";
import { useTranslation } from "react-i18next";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import FolderIcon from "lucide-react/dist/esm/icons/folder.mjs";
import FolderOpenIconLucide from "lucide-react/dist/esm/icons/folder-open.mjs";
import MoreHorizontalIcon from "lucide-react/dist/esm/icons/more-horizontal.mjs";
import PinIcon from "lucide-react/dist/esm/icons/pin.mjs";
import PinOffIcon from "lucide-react/dist/esm/icons/pin-off.mjs";
import GitBranchIcon from "lucide-react/dist/esm/icons/git-branch.mjs";
import type { Project, SessionMeta } from "../../features/project/projectSlice";
import { SessionList } from "./SessionList";
import type { ContextMenuAnchor } from "./SidebarContextMenu";

export interface ProjectGroupProps {
  project: Project;
  isExpanded: boolean;
  isMenuOpen: boolean;
  projectSessions: SessionMeta[];
  activeSessionId: string | null;
  emptySessionsMessage: string;
  onToggleProject: (projectId: string) => void;
  onToggleProjectPin: (projectId: string, currentlyPinned: boolean) => void;
  onNewSession: (projectId: string, workspaceMode?: "direct" | "isolated") => void;
  onOpenProjectMenu: (project: Project, anchor: ContextMenuAnchor) => void;
  onCloseProjectMenu?: () => void;
  onSelectSession: (sessionId: string, projectId: string) => void;
  onDeleteSession: (sessionId: string, projectId: string) => void;
  onTogglePinSession: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
}

export const ProjectGroup = memo(function ProjectGroup({
  project,
  isExpanded,
  isMenuOpen,
  projectSessions,
  activeSessionId,
  emptySessionsMessage,
  onToggleProject,
  onToggleProjectPin,
  onNewSession,
  onOpenProjectMenu,
  onCloseProjectMenu,
  onSelectSession,
  onDeleteSession,
  onTogglePinSession,
}: ProjectGroupProps) {
  const { t } = useTranslation();
  const isPinned = Boolean(project.pinned);
  const suppressNextClickRef = useRef(false);
  const moreActionsLabel = t("sidebar.actions.moreActions");

  return (
    <div className="project-group">
      <div
        className={`sidebar-project-row ${isMenuOpen ? "sidebar-project-row-menu-open" : ""}`}
        onClick={() => onToggleProject(project.id)}
      >
        <span className="sidebar-row-content">
          {isExpanded ? (
            <FolderOpenIconLucide size={15} color="var(--text-tertiary)" />
          ) : (
            <FolderIcon size={15} color="var(--text-tertiary)" />
          )}
          <span className="sidebar-row-text">{project.name}</span>
        </span>
        <span className="sidebar-row-actions">
          <button
            type="button"
            className="sidebar-context-trigger sidebar-pin-btn"
            onClick={(e) => {
              e.stopPropagation();
              onToggleProjectPin(project.id, isPinned);
            }}
            title={isPinned ? t("sidebar.actions.unpin") : t("sidebar.actions.pin")}
            aria-label={isPinned ? t("sidebar.actions.unpin") : t("sidebar.actions.pin")}
          >
            {isPinned ? <PinOffIcon size={13} /> : <PinIcon size={13} />}
          </button>
          <button
            type="button"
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
            type="button"
            className="sidebar-context-trigger"
            onClick={(e) => {
              e.stopPropagation();
              onNewSession(project.id);
            }}
            title={t("sidebar.actions.newSession")}
            aria-label={t("sidebar.actions.newSession")}
          >
            <PlusIcon size={13} />
          </button>
          <button
            type="button"
            className="sidebar-context-trigger"
            aria-haspopup="menu"
            aria-expanded={isMenuOpen}
            aria-label={`${moreActionsLabel}: ${project.name}`}
            title={moreActionsLabel}
            onPointerDown={(e) => {
              e.stopPropagation();
              if (isMenuOpen) {
                suppressNextClickRef.current = true;
              }
            }}
            onClick={(e) => {
              e.stopPropagation();
              if (suppressNextClickRef.current) {
                suppressNextClickRef.current = false;
                onCloseProjectMenu?.();
                return;
              }
              const rect = e.currentTarget.getBoundingClientRect();
              onOpenProjectMenu(project, {
                rect: {
                  left: rect.left,
                  right: rect.right,
                  top: rect.top,
                  bottom: rect.bottom,
                  width: rect.width,
                  height: rect.height,
                },
                x: e.clientX,
                y: e.clientY,
                triggerEl: e.currentTarget,
                openedByKeyboard: e.detail === 0,
              });
            }}
          >
            <MoreHorizontalIcon size={14} />
          </button>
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
              onDeleteSession={onDeleteSession}
              onTogglePinSession={onTogglePinSession}
            />
          </div>
        </div>
      )}
    </div>
  );
});
