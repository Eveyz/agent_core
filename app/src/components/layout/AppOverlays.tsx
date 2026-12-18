import { memo, useCallback, useEffect, useRef, useState } from 'react';
import { useSelector } from 'react-redux';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import type { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useThemeEffect } from '../../hooks/useThemeEffect';
import {
  setAppearance,
  setThemePreset,
  setFontPreset,
  setFontSize,
} from '../../features/settings/settingsSlice';
import { dismissCronToast } from '../../features/schedules/schedulesSlice';
import {
  selectPendingApprovalCount,
  selectPendingApprovals,
  selectHasActivePendingClarification,
  selectActivePendingClarification,
  pendingClarificationEqual,
} from '../../features/chat/chatSlice';
import ApprovalBlockUI from '../chat/ApprovalBlockUI';
import ClarificationOverlay from '../chat/ClarificationOverlay';

/** Isolates theme/typography subscriptions so changing settings never re-renders App. */
export const ThemeSync = memo(function ThemeSync() {
  const dispatch = useAppDispatch();
  const appearance = useSelector((state: RootState) => state.settings.appearance);
  const themePreset = useSelector((state: RootState) => state.settings.themePreset);
  const fontPreset = useSelector((state: RootState) => state.settings.fontPreset);
  const fontSize = useSelector((state: RootState) => state.settings.fontSize);

  const handleExternalThemeSync = useCallback(
    (next: {
      appearance?: 'system' | 'dark' | 'light';
      themePreset?: 'warm-paper' | 'swiss-hairline' | 'precision-graphite' | 'nordic-mist';
      fontPreset?: 'editorial-serif' | 'claude-hybrid' | 'modern-sans' | 'terminal-mono';
      fontSize?: 'compact' | 'default' | 'comfortable' | 'large';
    }) => {
      if (next.appearance) dispatch(setAppearance(next.appearance));
      if (next.themePreset) dispatch(setThemePreset(next.themePreset));
      if (next.fontPreset) dispatch(setFontPreset(next.fontPreset));
      if (next.fontSize) dispatch(setFontSize(next.fontSize));
    },
    [dispatch],
  );

  useThemeEffect(appearance, themePreset, fontPreset, fontSize, handleExternalThemeSync);
  return null;
});

/** Isolates approval & clarification overlay subscriptions and auto-scroll triggers out of App. */
export const ComposerOverlays = memo(function ComposerOverlays({
  scrollToBottom,
}: {
  scrollToBottom: (behavior?: ScrollBehavior) => void;
}) {
  const pendingApprovalCount = useSelector(selectPendingApprovalCount);
  const pendingApprovals = useSelector(selectPendingApprovals);
  const hasActivePendingClarification = useSelector(selectHasActivePendingClarification);
  const activePendingClarification = useSelector(
    selectActivePendingClarification,
    pendingClarificationEqual,
  );
  const [approvalQueueIdx, setApprovalQueueIdx] = useState(0);

  const prevPendingRef = useRef(0);
  useEffect(() => {
    if (pendingApprovalCount > prevPendingRef.current) {
      scrollToBottom();
    }
    prevPendingRef.current = pendingApprovalCount;
  }, [pendingApprovalCount, scrollToBottom]);

  useEffect(() => {
    if (hasActivePendingClarification) {
      scrollToBottom();
    }
  }, [hasActivePendingClarification, scrollToBottom]);

  const clampedApprovalIdx =
    pendingApprovals.length > 0
      ? Math.min(approvalQueueIdx, pendingApprovals.length - 1)
      : 0;
  const activePendingApproval = pendingApprovals[clampedApprovalIdx] ?? null;

  if (activePendingApproval) {
    return (
      <div className="approval-overlay-container">
        <ApprovalBlockUI
          key={activePendingApproval.prompt_id}
          block={activePendingApproval}
          isOverlay={true}
          queueIndex={clampedApprovalIdx}
          queueTotal={pendingApprovals.length}
          onQueueNavigate={setApprovalQueueIdx}
        />
      </div>
    );
  }
  if (activePendingClarification) {
    return (
      <div className="approval-overlay-container">
        <ClarificationOverlay
          key={activePendingClarification.prompt_id}
          block={activePendingClarification}
          isOverlay={true}
        />
      </div>
    );
  }
  return null;
});

/** Isolates scheduled-run toast state and its 8-second auto-dismiss timer out of App. */
export const CronToast = memo(function CronToast({
  onOpenSession,
}: {
  onOpenSession: (sessionId: string, projectId: string | null) => void;
}) {
  const dispatch = useAppDispatch();
  const latestCronToast = useSelector((state: RootState) => state.schedules.latestToast);

  useEffect(() => {
    if (!latestCronToast) return;
    const timer = setTimeout(() => {
      dispatch(dismissCronToast());
    }, 8000);
    return () => clearTimeout(timer);
  }, [latestCronToast, dispatch]);

  if (!latestCronToast) return null;

  return (
    <div
      className={`cron-chat-toast ${latestCronToast.status === 'failed' ? 'failed' : ''}`}
      role="status"
      aria-live="polite"
    >
      <div className="cron-chat-toast-head">
        <span className="cron-chat-toast-title">
          <ClockIcon size={13} aria-hidden="true" style={{ color: 'var(--accent)', flexShrink: 0 }} />
          {latestCronToast.job_name}
        </span>
        <span style={{ fontSize: 11, color: 'var(--text-tertiary)', fontWeight: 500 }}>
          {latestCronToast.status}
        </span>
      </div>
      {latestCronToast.preview && (
        <div className="cron-chat-toast-preview">{latestCronToast.preview}</div>
      )}
      <div className="cron-chat-toast-actions">
        <button
          type="button"
          className="cron-chat-toast-btn"
          onClick={() => dispatch(dismissCronToast())}
        >
          Dismiss
        </button>
        <button
          type="button"
          className="cron-chat-toast-btn primary"
          onClick={() =>
            onOpenSession(latestCronToast.session_id, latestCronToast.project_id)
          }
        >
          Open Chat →
        </button>
      </div>
    </div>
  );
});
