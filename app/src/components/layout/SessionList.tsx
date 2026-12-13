import { memo, useCallback, useEffect, useMemo, useState, type MouseEvent } from "react";
import { useTranslation } from "react-i18next";
import { SessionMeta } from "../../features/project/projectSlice";
import { formatTimeAgo } from "../../utils/time";
import TrashIcon from "lucide-react/dist/esm/icons/trash.mjs";
import MoreHorizontalIcon from "lucide-react/dist/esm/icons/more-horizontal.mjs";
import PinIcon from "lucide-react/dist/esm/icons/pin.mjs";
import PinOffIcon from "lucide-react/dist/esm/icons/pin-off.mjs";
import GitBranchIcon from "lucide-react/dist/esm/icons/git-branch.mjs";
import LayersIcon from "lucide-react/dist/esm/icons/layers.mjs";
import ClockIcon from "lucide-react/dist/esm/icons/clock.mjs";

const INITIAL_VISIBLE_SESSIONS = 6;
const EXPAND_BATCH_SIZE = 30;
const ACTIONS_VISIBLE_STYLE = { display: "flex" } as const;
const EMPTY_LIST_STYLE = {
  padding: "8px 20px",
  color: "var(--text-tertiary)",
  fontSize: "12px",
} as const;

// Single shared minute-quantized clock across all SessionList instances so
// `nowMs` stays referentially identical between clicks (preventing `memo` busts)
// while relative ages ("3m", "2h") stay fresh without per-list intervals.
let sharedMinuteNow = Date.now();
let sharedMinuteTimer: ReturnType<typeof setInterval> | null = null;
const minuteListeners = new Set<(now: number) => void>();

function useSharedMinuteNow(): number {
  const [nowMs, setNowMs] = useState(() => sharedMinuteNow);
  useEffect(() => {
    const listener = (next: number) => setNowMs(next);
    minuteListeners.add(listener);
    if (sharedMinuteTimer === null && typeof window !== "undefined") {
      sharedMinuteTimer = window.setInterval(() => {
        if (typeof document !== "undefined" && document.visibilityState !== "visible") return;
        sharedMinuteNow = Date.now();
        for (const cb of minuteListeners) cb(sharedMinuteNow);
      }, 60_000);
    }
    return () => {
      minuteListeners.delete(listener);
      if (minuteListeners.size === 0 && sharedMinuteTimer !== null) {
        window.clearInterval(sharedMinuteTimer);
        sharedMinuteTimer = null;
      }
    };
  }, []);
  return nowMs;
}

interface SessionRowLabels {
  untitled: string;
  pin: string;
  unpin: string;
  deleteSession: string;
}

// ── Session row (memoized leaf: 3 DOM nodes / 0 SVGs when idle) ──────

interface SessionRowProps {
  session: SessionMeta;
  projectId: string;
  isActive: boolean;
  isProcessing: boolean;
  unreadCount: number;
  isMenuOpen: boolean;
  nowMs: number;
  labels: SessionRowLabels;
  hasPinAction: boolean;
  onSelect: (sessionId: string, projectId: string) => void;
  onDelete: (sessionId: string, projectId: string) => void;
  onTogglePin?: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
  onOpenMenu: (sessionId: string, x: number, y: number) => void;
}

export const SessionRow = memo(function SessionRow({
  session,
  projectId,
  isActive,
  isProcessing,
  unreadCount,
  isMenuOpen,
  nowMs,
  labels,
  hasPinAction,
  onSelect,
  onDelete,
  onTogglePin,
  onOpenMenu,
}: SessionRowProps) {
  const [hovered, setHovered] = useState(false);

  const isPinned = Boolean(session.pinned);
  const isCron = session.session_type === "cron" || session.id.startsWith("cron-");
  const isIsolated = session.workspace_mode === "isolated";
  const showActions = hovered || isMenuOpen;

  const handleRowClick = useCallback(() => {
    onSelect(session.id, projectId);
  }, [onSelect, session.id, projectId]);

  const handleMouseEnter = useCallback(() => {
    setHovered(true);
  }, []);

  const handleMouseLeave = useCallback(() => {
    setHovered(false);
  }, []);

  const handlePinClick = useCallback(
    (e: MouseEvent<HTMLButtonElement>) => {
      e.stopPropagation();
      onTogglePin?.(session.id, projectId, isPinned);
    },
    [onTogglePin, session.id, projectId, isPinned],
  );

  const handleMenuClick = useCallback(
    (e: MouseEvent<HTMLButtonElement>) => {
      e.stopPropagation();
      onOpenMenu(session.id, e.clientX, e.clientY);
    },
    [onOpenMenu, session.id],
  );

  const handleDeleteClick = useCallback(
    (e: MouseEvent<HTMLButtonElement>) => {
      e.stopPropagation();
      onDelete(session.id, projectId);
    },
    [onDelete, session.id, projectId],
  );

  const isolationLabel = isIsolated
    ? session.isolation_kind === "git_worktree"
      ? session.worktree_branch
        ? `Worktree (${session.worktree_branch})`
        : "Git Worktree"
      : "Isolated Snapshot (CoW)"
    : "";

  return (
    <div
      className={`session-row ${isActive ? "session-row-active" : ""} ${unreadCount > 0 ? "session-row-unread" : ""}`}
      onClick={handleRowClick}
      onMouseEnter={handleMouseEnter}
      onMouseLeave={handleMouseLeave}
    >
      {isCron && (
        <span
          className="session-cron-badge"
          title="Scheduled Task Chat"
          aria-label="Scheduled Task Chat"
        >
          <ClockIcon size={11} aria-hidden="true" />
        </span>
      )}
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
        {session.title || labels.untitled}
      </span>
      {unreadCount > 0 && (
        <span
          className="session-unread-dot"
          title={`${unreadCount} new scheduled update${unreadCount > 1 ? "s" : ""}`}
          aria-label={`${unreadCount} unread scheduled updates`}
        >
          {unreadCount > 9 ? "9+" : unreadCount}
        </span>
      )}
      {showActions ? (
        <span className="session-row-actions" style={ACTIONS_VISIBLE_STYLE}>
          {hasPinAction && (
            <button
              type="button"
              className="sidebar-context-trigger sidebar-pin-btn"
              onClick={handlePinClick}
              title={isPinned ? labels.unpin : labels.pin}
            >
              {isPinned ? <PinOffIcon size={12} /> : <PinIcon size={12} />}
            </button>
          )}
          <button
            type="button"
            className="sidebar-context-trigger"
            onClick={handleMenuClick}
          >
            <MoreHorizontalIcon size={12} />
          </button>
          <button
            type="button"
            className="sidebar-context-trigger session-delete-btn"
            onClick={handleDeleteClick}
            title={labels.deleteSession}
          >
            <TrashIcon size={12} />
          </button>
        </span>
      ) : (
        <span className="session-row-time">
          {isProcessing ? (
            <span className="session-processing-spinner" />
          ) : (
            formatTimeAgo(session.updated_at, nowMs)
          )}
        </span>
      )}
    </div>
  );
});

// ── Session list (progressive batches + single hoisted context menu) ──

interface SessionListProps {
  projectId: string;
  sessions: SessionMeta[];
  activeSessionId: string | null;
  onSelectSession: (sessionId: string, projectId: string) => void;
  title?: string;
  emptyMessage: string;
  processingBySession: Record<string, boolean>;
  unreadBySession?: Record<string, number>;
  onDeleteSession: (sessionId: string, projectId: string) => void;
  onTogglePinSession?: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
  paddingLeft?: string;
  initialLimit?: number;
}

export const SessionList = memo(function SessionList({
  projectId,
  sessions,
  activeSessionId,
  onSelectSession,
  emptyMessage,
  processingBySession,
  unreadBySession,
  onDeleteSession,
  onTogglePinSession,
  paddingLeft,
  initialLimit = INITIAL_VISIBLE_SESSIONS,
}: SessionListProps) {
  const { t } = useTranslation();
  const [visibleLimit, setVisibleLimit] = useState(initialLimit);
  const [menuState, setMenuState] = useState<{
    sessionId: string;
    x: number;
    y: number;
  } | null>(null);

  // If the restored/active session lies past the initial slice, expand just
  // enough batches so the user always sees their active session highlighted.
  useEffect(() => {
    if (!activeSessionId) return;
    const idx = sessions.findIndex((s) => s.id === activeSessionId);
    if (idx >= visibleLimit) {
      const needed =
        initialLimit + Math.ceil((idx + 1 - initialLimit) / EXPAND_BATCH_SIZE) * EXPAND_BATCH_SIZE;
      setVisibleLimit((prev) => Math.max(prev, needed));
    }
  }, [activeSessionId, sessions, visibleLimit, initialLimit]);

  const labels = useMemo<SessionRowLabels>(
    () => ({
      untitled: t("sidebar.projectsSection.untitledSession"),
      pin: t("sidebar.actions.pin"),
      unpin: t("sidebar.actions.unpin"),
      deleteSession: t("sidebar.projectsSection.deleteSession"),
    }),
    [t],
  );

  const handleOpenMenu = useCallback((sessionId: string, x: number, y: number) => {
    setMenuState({ sessionId, x, y });
  }, []);

  const handleCloseMenu = useCallback(() => {
    setMenuState(null);
  }, []);

  const handleMenuDelete = useCallback(
    (e: MouseEvent<HTMLDivElement>) => {
      e.stopPropagation();
      const targetId = menuState?.sessionId;
      setMenuState(null);
      if (targetId) {
        onDeleteSession(targetId, projectId);
      }
    },
    [menuState, onDeleteSession, projectId],
  );

  const toggleStyle = useMemo(
    () => (paddingLeft ? { paddingLeft } : undefined),
    [paddingLeft],
  );

  const nowMs = useSharedMinuteNow();

  if (sessions.length === 0) {
    return emptyMessage ? (
      <div style={EMPTY_LIST_STYLE}>{emptyMessage}</div>
    ) : null;
  }

  const effectiveLimit = Math.min(visibleLimit, sessions.length);
  const visibleSessions =
    effectiveLimit < sessions.length ? sessions.slice(0, effectiveLimit) : sessions;
  const remainingCount = sessions.length - effectiveLimit;
  const isExpandedBeyondInitial = effectiveLimit > initialLimit;
  const hasPinAction = Boolean(onTogglePinSession);

  return (
    <>
      {visibleSessions.map((session) => (
        <SessionRow
          key={session.id}
          session={session}
          projectId={projectId}
          isActive={activeSessionId === session.id}
          isProcessing={Boolean(processingBySession[session.id])}
          unreadCount={unreadBySession?.[session.id] ?? 0}
          isMenuOpen={menuState?.sessionId === session.id}
          nowMs={nowMs}
          labels={labels}
          hasPinAction={hasPinAction}
          onSelect={onSelectSession}
          onDelete={onDeleteSession}
          onTogglePin={onTogglePinSession}
          onOpenMenu={handleOpenMenu}
        />
      ))}
      {remainingCount > 0 && (
        <div
          className="session-expand-toggle"
          style={toggleStyle}
          onClick={() => setVisibleLimit((prev) => prev + EXPAND_BATCH_SIZE)}
        >
          {t("sidebar.projectsSection.seeAll", { count: remainingCount })}
        </div>
      )}
      {isExpandedBeyondInitial && (
        <div
          className="session-expand-toggle"
          style={toggleStyle}
          onClick={() => setVisibleLimit(initialLimit)}
        >
          {t("sidebar.projectsSection.viewLess")}
        </div>
      )}
      {menuState && (
        <>
          <div className="context-menu-backdrop" onClick={handleCloseMenu} />
          <div
            className="context-menu"
            style={{ left: menuState.x, top: menuState.y }}
            onClick={(e) => e.stopPropagation()}
          >
            <div
              className="context-menu-item context-menu-danger"
              onClick={handleMenuDelete}
            >
              <TrashIcon size={13} /> {t("sidebar.actions.delete")}
            </div>
          </div>
        </>
      )}
    </>
  );
});
