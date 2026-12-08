import { useState } from "react";
import { useTranslation } from "react-i18next";
import { SessionMeta } from "../../features/project/projectSlice";
import { formatTimeAgo } from "../../utils/time";
import TrashIcon from "lucide-react/dist/esm/icons/trash.mjs";
import MoreHorizontalIcon from "lucide-react/dist/esm/icons/more-horizontal.mjs";
import PinIcon from "lucide-react/dist/esm/icons/pin.mjs";
import PinOffIcon from "lucide-react/dist/esm/icons/pin-off.mjs";
import GitBranchIcon from "lucide-react/dist/esm/icons/git-branch.mjs";
import LayersIcon from "lucide-react/dist/esm/icons/layers.mjs";

// ── Context menu hook ────────────────────────────────────────────────

function useContextMenu() {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState({ x: 0, y: 0 });

  return { open, setOpen, pos, setPos };
}

// ── Session context menu ─────────────────────────────────────────────

function SessionContextMenu({
  sessionId,
  onDelete,
}: {
  sessionId: string;
  onDelete: (sessionId: string) => void;
}) {
  const { t } = useTranslation();
  const { open, setOpen, pos, setPos } = useContextMenu();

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
        <MoreHorizontalIcon size={12} />
      </button>
      {open && (
        <>
          <div className="context-menu-backdrop" onClick={() => setOpen(false)} />
          <div
            className="context-menu"
            style={{ left: pos.x, top: pos.y }}
            onClick={(e) => e.stopPropagation()}
          >
            <div
              className="context-menu-item context-menu-danger"
              onClick={(e) => {
                e.stopPropagation();
                setOpen(false);
                onDelete(sessionId);
              }}
            >
              <TrashIcon size={13} /> {t("sidebar.actions.delete")}
            </div>
          </div>
        </>
      )}
    </>
  );
}

// ── Session row ──────────────────────────────────────────────────────

interface SessionRowProps {
  session: SessionMeta;
  isActive: boolean;
  isProcessing: boolean;
  onSelect: (sessionId: string) => void;
  onDelete: (sessionId: string) => void;
  onTogglePin?: (sessionId: string) => void;
}

function SessionRow({
  session,
  isActive,
  isProcessing,
  onSelect,
  onDelete,
  onTogglePin,
}: SessionRowProps) {
  const { t } = useTranslation();
  const isPinned = Boolean(session.pinned);
  const isIsolated = session.workspace_mode === "isolated";
  const isolationLabel =
    session.isolation_kind === "git_worktree"
      ? session.worktree_branch
        ? `Worktree (${session.worktree_branch})`
        : "Git Worktree"
      : "Isolated Snapshot (CoW)";

  return (
    <div
      className={`session-row ${isActive ? "session-row-active" : ""}`}
      onClick={() => onSelect(session.id)}
    >
      {isIsolated && (
        <span
          className="session-isolation-badge"
          title={isolationLabel}
          aria-label={isolationLabel}
        >
          {session.isolation_kind === "git_worktree" ? (
            <GitBranchIcon size={11} />
          ) : (
            <LayersIcon size={11} />
          )}
        </span>
      )}
      <span className="session-row-text">
        {session.title || t("sidebar.projectsSection.untitledSession")}
      </span>
      <span className="session-row-time">
        {isProcessing ? (
          <span className="session-processing-spinner" />
        ) : (
          formatTimeAgo(session.updated_at)
        )}
      </span>
      <span className="session-row-actions">
        {onTogglePin && (
          <button
            className="sidebar-context-trigger sidebar-pin-btn"
            onClick={(e) => {
              e.stopPropagation();
              onTogglePin(session.id);
            }}
            title={isPinned ? t("sidebar.actions.unpin") : t("sidebar.actions.pin")}
          >
            {isPinned ? <PinOffIcon size={12} /> : <PinIcon size={12} />}
          </button>
        )}
        <SessionContextMenu
          sessionId={session.id}
          onDelete={onDelete}
        />
        <button
          className="sidebar-context-trigger session-delete-btn"
          onClick={(e) => {
            e.stopPropagation();
            onDelete(session.id);
          }}
          title={t("sidebar.projectsSection.deleteSession")}
        >
          <TrashIcon size={12} />
        </button>
      </span>
    </div>
  );
}

// ── Session list ─────────────────────────────────────────────────────

interface SessionListProps {
  sessions: SessionMeta[];
  activeSessionId: string | null;
  onSelectSession: (sessionId: string) => void;
  title: string;
  emptyMessage: string;
  processingBySession: Record<string, boolean>;
  onDeleteSession: (sessionId: string) => void;
  onTogglePinSession?: (sessionId: string) => void;
  paddingLeft?: string;
}

export function SessionList({
  sessions,
  activeSessionId,
  onSelectSession,
  emptyMessage,
  processingBySession,
  onDeleteSession,
  onTogglePinSession,
  paddingLeft,
}: SessionListProps) {
  const { t } = useTranslation();
  const maxInitial = 6;
  const [fullyExpanded, setFullyExpanded] = useState(false);

  if (sessions.length === 0) {
    return (
      <div
        style={{ padding: "8px 20px", color: "var(--text-tertiary)", fontSize: "12px" }}
      >
        {emptyMessage}
      </div>
    );
  }

  const visibleSessions = fullyExpanded
    ? sessions
    : sessions.slice(0, maxInitial);
  const hiddenCount = sessions.length - maxInitial;

  return (
    <>
      {visibleSessions.map((session) => (
        <SessionRow
          key={session.id}
          session={session}
          isActive={activeSessionId === session.id}
          isProcessing={processingBySession[session.id] ?? false}
          onSelect={onSelectSession}
          onDelete={onDeleteSession}
          onTogglePin={onTogglePinSession}
        />
      ))}
      {!fullyExpanded && hiddenCount > 0 && (
        <div
          className="session-expand-toggle"
          style={paddingLeft ? { paddingLeft } : undefined}
          onClick={() => setFullyExpanded(true)}
        >
          {t("sidebar.projectsSection.seeAll", { count: hiddenCount })}
        </div>
      )}
      {fullyExpanded && hiddenCount > 0 && (
        <div
          className="session-expand-toggle"
          style={paddingLeft ? { paddingLeft } : undefined}
          onClick={() => setFullyExpanded(false)}
        >
          {t("sidebar.projectsSection.viewLess")}
        </div>
      )}
    </>
  );
}
