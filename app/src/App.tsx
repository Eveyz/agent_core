import React, { Suspense, useState, useEffect, useCallback, useRef } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useSelector, useStore, shallowEqual } from 'react-redux';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import { RootState } from './store';
import {
  selectEntryIds,
  selectHasActivePendingApproval,
  selectHasActivePendingClarification,
  selectPendingSteerCount,
  selectViewingSubagentPath,
  selectIsResumingActive,
} from './features/chat/chatSlice';
import { openSettings, fetchConfig } from './features/settings/settingsSlice';
import { selectHasUsableProvider } from './features/settings/providerReadiness';
import { fetchAgents } from './features/agents/agentSlice';
import {
  fetchProjects,
  fetchProjectSessions,
  resumeSession,
  setActiveProject,
  setActiveSession,
} from './features/project/projectSlice';
import {
  applyCronEvent,
  fetchCronDashboard,
  fetchJobRuns,
  markCronSessionRead,
  markCronSessionUnread,
  type CronChatUpdatedEvent,
  type CronEvent,
} from './features/schedules/schedulesSlice';
import {
  toggleRightSidebar,
  closeRightSidebar,
  requestComposerPrefill,
} from './features/ui/uiSlice';
import { useAppDispatch } from './hooks/useAppDispatch';
import { useAgentEventListener } from './hooks/useAgentEventListener';
import { usePreviewEvents } from './hooks/usePreviewEvents';
import { useKeyboardShortcuts } from './hooks/useKeyboardShortcuts';
import { useSessionLoader } from './hooks/useSessionLoader';
import { useVisibilityResync } from './hooks/useVisibilityResync';
import { useSendMessage } from './hooks/useSendMessage';
import { setSessionDraft } from './hooks/useSessionDraft';
import { useResizableSidebar } from './hooks/useResizableSidebar';

import { Sidebar, type AppView } from './components/layout/Sidebar';
import { EmptyState } from './components/chat/EmptyState';
import { ChatInput } from './components/chat/ChatInput';
import { CustomTitleBar } from './components/layout/CustomTitleBar';
import { AppHeader } from './components/layout/AppHeader';
import { ChatArea } from './components/layout/ChatArea';
import { ThemeSync, ComposerOverlays, CronToast } from './components/layout/AppOverlays';
import { getActiveSessionTitle } from './utils/chatUtils';
import type { WorkflowLibraryEntry } from './features/workflow/types';

const WorkflowEditor = React.lazy(() =>
  import('./components/workflow/WorkflowEditor').then((m) => ({ default: m.WorkflowEditor })),
);
const AgentsPage = React.lazy(() =>
  import('./components/agents/AgentsPage').then((m) => ({ default: m.AgentsPage })),
);
const SchedulesPage = React.lazy(() =>
  import('./components/schedules/SchedulesPage').then((m) => ({ default: m.SchedulesPage })),
);
const SubagentDetailPage = React.lazy(() =>
  import('./components/chat/SubagentDetailPage').then((m) => ({ default: m.SubagentDetailPage })),
);
const SettingsModal = React.lazy(() => import('./components/settings/SettingsModal'));
const OnboardingView = React.lazy(() =>
  import('./components/onboarding/OnboardingView').then((m) => ({ default: m.OnboardingView })),
);
const RightSidebar = React.lazy(() =>
  import('./components/layout/RightSidebar').then((m) => ({ default: m.RightSidebar })),
);

import './App.css';

const SessionLoader = () => (
  <div className="empty-state">
    <div className="session-loader-minimal">
      <LoaderIcon className="animate-spin" size={18} style={{ color: 'var(--accent)' }} />
      <span>Resuming session…</span>
    </div>
  </div>
);

const LEFT_SIDEBAR_EXPANDED_STYLE: React.CSSProperties = { width: 260 };
const CHAT_INPUT_WRAPPER_STYLE: React.CSSProperties = { position: 'relative', width: '100%' };
const LAZY_FALLBACK_STYLE: React.CSSProperties = {
  display: 'flex',
  alignItems: 'center',
  justifyContent: 'center',
  height: '100%',
  color: 'var(--text-muted)',
};

function App() {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  const entryIds = useSelector(selectEntryIds);
  const entriesLength = entryIds.length;
  const isProcessing = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    return sid ? !!state.chat.processing[sid] : false;
  });
  const isResuming = useSelector(selectIsResumingActive);
  const isSessionHydrated = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    if (!sid) return true;
    return Boolean(
      state.chat._resumedFromBackend[sid] ||
        (state.chat.entries[sid]?.length ?? 0) > 0,
    );
  });
  const activeSessionHasPersistedMessages = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    if (!sid) return false;
    const pid = state.project.activeProjectId;
    const list = pid ? state.project.sessions[pid] : undefined;
    const meta = list?.find((s) => s.id === sid);
    return meta ? meta.message_count > 0 : true;
  });

  const hasConfig = useSelector((state: RootState) => Boolean(state.settings.config));
  const defaultModel = useSelector((state: RootState) => state.settings.config?.default_model || '');
  const hasUsableProvider = useSelector(selectHasUsableProvider);
  const settingsLoading = useSelector((state: RootState) => state.settings.loading);
  const onboardingDismissed = useSelector((state: RootState) => Boolean(state.settings.onboardingDismissed));
  const onboardingReplaying = useSelector((state: RootState) => Boolean(state.settings.onboardingReplaying));
  const showOnboarding = Boolean(
    hasConfig &&
      !settingsLoading &&
      (onboardingReplaying || (!hasUsableProvider && !onboardingDismissed)),
  );
  const settingsIsOpen = useSelector((state: RootState) => state.settings.isOpen);

  const activeProjectId = useSelector((state: RootState) => state.project.activeProjectId);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const projectsLoaded = useSelector((state: RootState) => state.project.projects.length > 0);
  const sessionTitle = useSelector((state: RootState) => getActiveSessionTitle(state.project));
  const activeSessionHasUnreadCron = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    return sid ? (state.schedules.unreadSessions[sid] ?? 0) > 0 : false;
  });

  const hasActivePendingApproval = useSelector(selectHasActivePendingApproval);
  const hasActivePendingClarification = useSelector(selectHasActivePendingClarification);
  const pendingSteerCount = useSelector(selectPendingSteerCount);
  const viewingSubagentPath = useSelector(selectViewingSubagentPath, shallowEqual);
  const activeSubagentId =
    viewingSubagentPath.length > 0
      ? viewingSubagentPath[viewingSubagentPath.length - 1].id
      : null;

  const [activeView, setActiveView] = useState<AppView>('chat');
  const activeViewRef = useRef<AppView>(activeView);
  activeViewRef.current = activeView;
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const rightSidebarExpanded = useSelector((state: RootState) => state.ui.rightSidebarExpanded);

  // Ref handle bridged into ChatArea's own useAutoScroll so `isAtBottom` toggles
  // never re-render App, Sidebar, AppHeader, ChatInput, or RightSidebar.
  const chatScrollToBottomRef = useRef<((behavior?: ScrollBehavior) => void) | null>(null);
  const scrollToBottom = useCallback((behavior?: ScrollBehavior) => {
    chatScrollToBottomRef.current?.(behavior);
  }, []);

  const continueWorkflowInChat = useCallback((entry: WorkflowLibraryEntry) => {
    const text = `/workflow edit ${entry.workflow_id}`;
    const sid = store.getState().project.activeSessionId;
    if (sid) {
      setSessionDraft(sid, text);
    }
    setActiveView('chat');
    dispatch(requestComposerPrefill(text));
  }, [dispatch, store]);

  useEffect(() => {
    if (activeSessionId) {
      setActiveView('chat');
    }
  }, [activeSessionId]);

  useEffect(() => {
    if (onboardingReplaying) {
      setActiveView('chat');
    }
  }, [onboardingReplaying]);

  const { sidebarRef: leftSidebarRef, onMouseDown: startLeftDrag } = useResizableSidebar(260, 200, 600, 'left');
  const { sidebarRef: rightSidebarRef, onMouseDown: startRightDrag } = useResizableSidebar(550, 300, 1200, 'right');

  useAgentEventListener();
  usePreviewEvents();
  useKeyboardShortcuts({ isProcessing, sessionId: activeSessionId });
  useVisibilityResync();
  useSessionLoader({
    projectsLoaded,
    activeProjectId,
    activeSessionId,
    scrollToBottom,
  });

  const {
    handleSend,
    handleQueueMessage,
    handleSendQueuedNow,
    handleRetry,
    handleAbort,
    handleSteer,
    handleBtwQuery,
  } = useSendMessage(scrollToBottom);

  const prevViewingSubagentPathLength = useRef(0);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (prevViewingSubagentPathLength.current > 0 && viewingSubagentPath.length === 0) {
      timer = setTimeout(() => scrollToBottom('auto'), 100);
    }
    prevViewingSubagentPathLength.current = viewingSubagentPath.length;
    return () => {
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [viewingSubagentPath.length, scrollToBottom]);

  useEffect(() => {
    dispatch(fetchConfig());
    dispatch(fetchProjects());
    dispatch(fetchAgents());
    dispatch(fetchCronDashboard());
  }, [dispatch]);

  // Global push listeners for scheduled task lifecycle events & generated sessions.
  useEffect(() => {
    let disposed = false;
    let refreshTimer: ReturnType<typeof setTimeout> | null = null;
    let cronScrollTimer: ReturnType<typeof setTimeout> | null = null;
    const unlisteners: Array<() => void> = [];

    const scheduleRefresh = (jobId?: string) => {
      if (refreshTimer) clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => {
        dispatch(fetchCronDashboard());
        const selected = store.getState().schedules.selectedJobId;
        if (jobId && selected === jobId) {
          dispatch(fetchJobRuns({ jobId }));
        }
      }, 120);
    };

    listen<CronEvent>('cronjob-event', (event) => {
      if (disposed) return;
      const ev = event.payload;
      dispatch(applyCronEvent(ev));
      scheduleRefresh(ev.job_id);
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else unlisteners.push(unlisten);
      })
      .catch(() => {});

    listen<CronChatUpdatedEvent>('cronjob-chat-updated', (event) => {
      if (disposed) return;
      const payload = event.payload;
      if (!payload?.session_id) return;
      if (payload.project_id) {
        dispatch(fetchProjectSessions({ projectId: payload.project_id, force: true }));
      }
      const viewingThisChat =
        activeViewRef.current === 'chat' &&
        store.getState().project.activeSessionId === payload.session_id;
      if (viewingThisChat) {
        dispatch(markCronSessionRead(payload.session_id));
        dispatch(resumeSession({ sessionId: payload.session_id, force: true })).then(() => {
          if (disposed) return;
          if (cronScrollTimer) clearTimeout(cronScrollTimer);
          cronScrollTimer = setTimeout(() => scrollToBottom('smooth'), 100);
        });
      } else {
        dispatch(markCronSessionUnread(payload));
      }
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else unlisteners.push(unlisten);
      })
      .catch(() => {});

    return () => {
      disposed = true;
      if (refreshTimer) clearTimeout(refreshTimer);
      if (cronScrollTimer) clearTimeout(cronScrollTimer);
      for (const fn of unlisteners) fn();
    };
  }, [dispatch, store, scrollToBottom]);

  // Clear unread indicator and refresh messages from SQLite whenever the user opens
  // a scheduled task chat that received new background runs while inactive.
  useEffect(() => {
    if (activeView !== 'chat' || !activeSessionId || !activeSessionHasUnreadCron) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    dispatch(markCronSessionRead(activeSessionId));
    dispatch(resumeSession({ sessionId: activeSessionId, force: true })).then(() => {
      if (!cancelled) {
        timer = setTimeout(() => scrollToBottom('auto'), 100);
      }
    });
    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [activeView, activeSessionId, activeSessionHasUnreadCron, dispatch, scrollToBottom]);

  const handleOpenSettings = useCallback(() => {
    dispatch(openSettings());
  }, [dispatch]);

  const handleOpenScheduledSession = useCallback(
    (sessionId: string, projectId: string | null) => {
      const targetProjectId = projectId && projectId.trim() ? projectId : '__adhoc_chat__';
      dispatch(markCronSessionRead(sessionId));
      dispatch(setActiveProject(targetProjectId));
      dispatch(fetchProjectSessions({ projectId: targetProjectId, force: true }));
      dispatch(setActiveSession(sessionId));
      dispatch(resumeSession({ sessionId, force: true }));
      setActiveView('chat');
    },
    [dispatch],
  );

  const handleToggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => !prev);
  }, []);

  const handleExpandSidebar = useCallback(() => {
    setSidebarCollapsed(false);
  }, []);

  const handleToggleRightSidebar = useCallback(() => {
    dispatch(toggleRightSidebar());
  }, [dispatch]);

  const handleCloseRightSidebar = useCallback(() => {
    dispatch(closeRightSidebar());
  }, [dispatch]);

  return (
    <div className="app-container">
      <ThemeSync />
      <div className="app-body">
        <div
          ref={leftSidebarRef}
          className={`sidebar-column${sidebarCollapsed ? ' sidebar-collapsed' : ''}`}
          style={sidebarCollapsed ? undefined : LEFT_SIDEBAR_EXPANDED_STYLE}
        >
          <CustomTitleBar
            sidebarCollapsed={sidebarCollapsed}
            onToggleSidebar={handleToggleSidebar}
          />
          <Sidebar
            onOpenSettings={handleOpenSettings}
            collapsed={sidebarCollapsed}
            activeView={activeView}
            onNavigate={setActiveView}
          />
        </div>
        {!sidebarCollapsed && <div className="resizer-handle" onMouseDown={startLeftDrag} />}
        {settingsIsOpen && (
          <Suspense fallback={null}>
            <SettingsModal />
          </Suspense>
        )}

        <main className="main-area">
          <AppHeader
            sessionTitle={sessionTitle}
            viewingSubagentPath={viewingSubagentPath}
            activeSessionId={activeSessionId}
            activeProjectId={activeProjectId}
            sidebarCollapsed={sidebarCollapsed}
            onExpandSidebar={handleExpandSidebar}
            rightSidebarExpanded={rightSidebarExpanded}
            onToggleRightSidebar={activeView === 'chat' ? handleToggleRightSidebar : undefined}
            hideTitle={activeView !== 'chat' || showOnboarding}
          />

          {activeView === 'agents' ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading agents...</div>}>
              <AgentsPage />
            </Suspense>
          ) : activeView === 'workflows' ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading workflow editor...</div>}>
              <WorkflowEditor onContinueInChat={continueWorkflowInChat} />
            </Suspense>
          ) : activeView === 'schedules' ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading scheduled tasks...</div>}>
              <SchedulesPage onOpenSession={handleOpenScheduledSession} />
            </Suspense>
          ) : showOnboarding ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading setup…</div>}>
              <OnboardingView />
            </Suspense>
          ) : activeSubagentId ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading subagent...</div>}>
              <SubagentDetailPage
                subagentId={activeSubagentId}
                isProcessing={isProcessing}
                defaultModel={defaultModel}
              />
            </Suspense>
          ) : (isResuming || (activeSessionId && !isSessionHydrated && activeSessionHasPersistedMessages)) &&
            entriesLength === 0 ? (
            <SessionLoader />
          ) : entriesLength === 0 ? (
            <EmptyState onSend={handleSend} />
          ) : (
            <ChatArea
              entryIds={entryIds}
              defaultModel={defaultModel}
              isProcessing={isProcessing}
              scrollToBottomRef={chatScrollToBottomRef}
              handleRetry={handleRetry}
              onSend={handleSend}
            />
          )}

          {activeView === 'chat' && !showOnboarding && (
            <div className="chat-input-wrapper-relative" style={CHAT_INPUT_WRAPPER_STYLE}>
              <ChatInput
                isProcessing={isProcessing}
                onSend={handleSend}
                onQueueMessage={handleQueueMessage}
                onSendQueuedNow={handleSendQueuedNow}
                currentModel={defaultModel}
                onAbort={handleAbort}
                onSteer={handleSteer}
                onBtwQuery={handleBtwQuery}
                pendingSteerCount={pendingSteerCount}
                disabled={
                  !hasUsableProvider ||
                  viewingSubagentPath.length > 0 ||
                  isResuming ||
                  hasActivePendingApproval ||
                  hasActivePendingClarification
                }
                disabledMessage={
                  !hasUsableProvider
                    ? 'Connect a model provider above to start chatting'
                    : isResuming
                    ? 'Resuming session...'
                    : hasActivePendingApproval
                    ? 'Awaiting approval...'
                    : hasActivePendingClarification
                    ? 'Awaiting your clarification...'
                    : 'the input chat is disabled for the subagent'
                }
              />
              <ComposerOverlays scrollToBottom={scrollToBottom} />
            </div>
          )}
        </main>

        {activeView === 'chat' && rightSidebarExpanded && (
          <div className="resizer-handle" onMouseDown={startRightDrag} />
        )}
        {activeView === 'chat' && rightSidebarExpanded && (
          <Suspense fallback={null}>
            <RightSidebar
              sidebarRef={rightSidebarRef}
              onToggle={handleCloseRightSidebar}
            />
          </Suspense>
        )}
      </div>
      <CronToast onOpenSession={handleOpenScheduledSession} />
    </div>
  );
}

export default App;
