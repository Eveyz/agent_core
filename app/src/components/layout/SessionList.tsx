import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSelector } from "react-redux";
import { useTranslation } from "react-i18next";
import type { RootState } from "../../store";
import { SessionMeta } from "../../features/project/projectSlice";
import { formatTimeAgo } from "../../utils/time";
import {
  SidebarContextMenu,
  type ContextMenuAnchor,
  type SidebarContextMenuItem,
} from "./SidebarContextMenu";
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
// `nowMs` stays referentially identical between clicks while relative ages
// stay fresh without per-list intervals.
let sharedMinuteNow = Date.now();
let sharedMinuteTimer: ReturnType<typeof setInterval> | null = null;
const minuteListeners = new Set<(now: number) => void>();

export function useSharedMinuteNow(): number {
  const [nowMs, setNowMs] = useState(() => {
    if (minuteListeners.size === 0) {
      sharedMinuteNow = Date.now();
    }
    return sharedMinuteNow;
  });
  useEffect(() => {
    const listener = (next: number) => setNowMs(next);
    if (minuteListeners.size === 0) {
      sharedMinuteNow = Date.now();
      setNowMs(sharedMinuteNow);
    }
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

/**
 * Isolated leaf for relative session timestamps so the 60s shared clock tick
 * ONLY updates timestamp text nodes — never Sidebar, SessionList, or SessionRow.
 */
const SessionTimeAgo = memo(function SessionTimeAgo({ updatedAt }: { updatedAt: string }) {
  const nowMs = useSharedMinuteNow();
  return <>{formatTimeAgo(updatedAt, nowMs)}</>;
});

export interface SessionRowLabels {
  untitled: string;
  pin: string;
  unpin: string;
  moreActions: string;
}

// ── Session row (memoized leaf: subscribes directly to its own processing & unread) ──

interface SessionRowProps {
  session: SessionMeta;
  projectId: string;
  isActive: boolean;
  isMenuOpen: boolean;
  labels: SessionRowLabels;
  hasPinAction: boolean;
  onSelect: (sessionId: string, projectId: string) => void;
  onTogglePin?: (sessionId: string, projectId: string, currentlyPinned: boolean) => void;
  onOpenMenu: (sessionId: string, projectId: string, anchor: ContextMenuAnchor) => void;
  onCloseMenu?: () => void;
}

export const SessionRow = memo(function SessionRow({
  session,
  projectId,
  isActive,
  isMenuOpen,
  labels,
  hasPinAction,
  onSelect,
  onTogglePin,
  onOpenMenu,
  onCloseMenu,
}: SessionRowProps) {
  const [hovered, setHovered] = useState(false);
  const suppressNextClickRef = useRef(false);

  // Leaf selectors: starting/stopping a turn or receiving a cron update ONLY
  // re-renders the single affected SessionRow — never Sidebar, ProjectGroup, or sibling rows.
  const isProcessing = useSelector((state: RootState) =>
    Boolean(state.chat?.processing?.[session.id]),
  );
  const unreadCount = useSelector(
    (state: RootState) => state.schedules?.unreadSessions?.[session.id] ?? 0,
  );

  const isPinned = Boolean(session.pinned);
  const isCron = session.session_type === "cron" || session.id.startsWith("cron-");
  const isIsolated = session.workspace_mode === "isolated";
  const showActions = hovered || isMenuOpen;

  const isolationLabel = isIsolated
    ? session.isolation_kind === "git_worktree"
      ? session.worktree_branch
        ? `Worktree (${session.worktree_branch})`
        : "Git Worktree"
      : "Isolated Snapshot (CoW)"
    : "";

  const sessionTitle = session.title || labels.untitled;

  return (
    <div
      className={`session-row ${isActive ? "session-row-active" : ""} ${unreadCount > 0 ? "session-row-unread" : ""} ${isMenuOpen ? "session-row-menu-open" : ""}`}
      onClick={() => onSelect(session.id, projectId)}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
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
        {sessionTitle}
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
              onClick={(e) => {
                e.stopPropagation();
                onTogglePin?.(session.id, projectId, isPinned);
              }}
              title={isPinned ? labels.unpin : labels.pin}
              aria-label={isPinned ? labels.unpin : labels.pin}
            >
              {isPinned ? <PinOffIcon size={12} /> : <PinIcon size={12} />}
            </button>
          )}
          <button
            type="button"
            className="sidebar-context-trigger"
            aria-haspopup="menu"
            aria-expanded={isMenuOpen}
            aria-label={`${labels.moreActions}: ${sessionTitle}`}
            title={labels.moreActions}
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
                onCloseMenu?.();
                return;
              }
              const rect = e.currentTarget.getBoundingClientRect();
              onOpenMenu(session.id, projectId, {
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
            <MoreHorizontalIcon size={12} />
          </button>
        </span>
      ) : (
        <span className="session-row-time">
          {isProcessing ? (
            <span className="session-processing-spinner" />
          ) : (
            <SessionTimeAgo updatedAt={session.updated_at} />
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
  emptyMessage: string;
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
  onDeleteSession,
  onTogglePinSession,
  paddingLeft,
  initialLimit = INITIAL_VISIBLE_SESSIONS,
}: SessionListProps) {
  const { t } = useTranslation();
  const [visibleLimit, setVisibleLimit] = useState(initialLimit);
  const [menuState, setMenuState] = useState<{
    sessionId: string;
    anchor: ContextMenuAnchor;
  } | null>(null);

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
      moreActions: t("sidebar.actions.moreActions"),
    }),
    [t],
  );

  const handleOpenMenu = useCallback(
    (sessionId: string, _pid: string, anchor: ContextMenuAnchor) => {
      setMenuState((prev) =>
        prev?.sessionId === sessionId ? null : { sessionId, anchor },
      );
    },
    [],
  );

  const handleCloseMenu = useCallback(() => {
    setMenuState(null);
  }, []);

  const menuItems = useMemo<SidebarContextMenuItem[]>(() => {
    if (!menuState) return [];
    const targetId = menuState.sessionId;
    return [
      {
        id: "delete",
        label: t("sidebar.actions.delete"),
        icon: <TrashIcon size={13} aria-hidden="true" />,
        danger: true,
        onSelect: () => onDeleteSession(targetId, projectId),
      },
    ];
  }, [menuState, onDeleteSession, projectId, t]);

  const toggleStyle = useMemo(
    () => (paddingLeft ? { paddingLeft } : undefined),
    [paddingLeft],
  );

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
          isMenuOpen={menuState?.sessionId === session.id}
          labels={labels}
          hasPinAction={hasPinAction}
          onSelect={onSelectSession}
          onTogglePin={onTogglePinSession}
          onOpenMenu={handleOpenMenu}
          onCloseMenu={handleCloseMenu}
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
        <SidebarContextMenu
          key={menuState.sessionId}
          anchor={menuState.anchor}
          items={menuItems}
          ariaLabel={labels.moreActions}
          onClose={handleCloseMenu}
        />
      )}
    </>
  );
});
