import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useSelector, useStore, shallowEqual } from 'react-redux';
import { RootState } from './store';
import {
  userMessageSent,
  agentAborted,
  sendFailed,
  runIdSet,
  selectEntryIds,
  selectPendingApprovalCount,
  selectHasActivePendingApproval,
  selectPendingApprovals,
  selectHasActivePendingClarification,
  selectActivePendingClarification,
  pendingClarificationEqual,
  selectPendingSteerCount,
  selectSubagentById,
  selectViewingSubagentPath,
  selectIsResumingActive,
  steerMessageQueued,
  steerMessageCancelled,
  btwAsked,
  goalCleared,
  plansHydrated,
  sessionCompacted,
} from './features/chat/chatSlice';
import { openSettings, openOnboarding, fetchConfig, setAppearance, setThemePreset, setFontPreset, setFontSize } from './features/settings/settingsSlice';
import { hasConfiguredProvider } from './features/settings/providerReadiness';
import { fetchAgents } from './features/agents/agentSlice';
import {
  fetchProjects,
  fetchProjectSessions,
  createSession,
  renameSession,
  resumeSession,
  setActiveProject,
  setActiveSession,
} from './features/project/projectSlice';
import {
  applyCronEvent,
  dismissCronToast,
  fetchCronDashboard,
  fetchJobRuns,
  markCronSessionRead,
  markCronSessionUnread,
  type CronChatUpdatedEvent,
  type CronEvent,
} from './features/schedules/schedulesSlice';
import { useAppDispatch } from './hooks/useAppDispatch';
import { useAgentEventListener, flushSessionLiveStreamsToRedux } from './hooks/useAgentEventListener';
import { usePreviewEvents } from './hooks/usePreviewEvents';
import { usePreviewToolHandler } from './hooks/usePreviewToolHandler';
import { useAutoScroll } from './hooks/useAutoScroll';
import { useThemeEffect } from './hooks/useThemeEffect';
import { useKeyboardShortcuts } from './hooks/useKeyboardShortcuts';
import { useWindowShow } from './hooks/useWindowShow';
import { useSessionLoader } from './hooks/useSessionLoader';
import { useVisibilityResync } from './hooks/useVisibilityResync';

import { Sidebar } from './components/layout/Sidebar';
import { EmptyState } from './components/chat/EmptyState';
import type { SendPayload } from './components/chat/imageAttachments';
import type { WorkflowLibraryEntry } from './features/workflow/types';
import { ChatInput } from './components/chat/ChatInput';
import { setSessionDraft } from './hooks/sessionDraftStore';
import ApprovalBlockUI from './components/chat/ApprovalBlockUI';
import ClarificationOverlay from './components/chat/ClarificationOverlay';
import { CustomTitleBar } from './components/layout/CustomTitleBar';
import { AppHeader } from './components/layout/AppHeader';
import { ChatArea } from './components/layout/ChatArea';
import { getActiveSessionTitle } from './utils/chatUtils';
import { useResizableSidebar } from './hooks/useResizableSidebar';
import type { RightSidebarOpenRequest, RightSidebarTab } from './components/layout/RightSidebar';
import React, { Suspense } from 'react';
const WorkflowEditor = React.lazy(() =>
  import('./components/workflow/WorkflowEditor').then(m => ({ default: m.WorkflowEditor }))
);
const AgentsPage = React.lazy(() =>
  import('./components/agents/AgentsPage').then(m => ({ default: m.AgentsPage }))
);
const SchedulesPage = React.lazy(() =>
  import('./components/schedules/SchedulesPage').then(m => ({ default: m.SchedulesPage }))
);
const SubagentDetailPage = React.lazy(() =>
  import('./components/chat/SubagentDetailPage').then(m => ({ default: m.SubagentDetailPage }))
);
const SettingsModal = React.lazy(() => import('./components/settings/SettingsModal'));
const OnboardingView = React.lazy(() =>
  import('./components/onboarding/OnboardingView').then(m => ({ default: m.OnboardingView }))
);
const RightSidebar = React.lazy(() =>
  import('./components/layout/RightSidebar').then(m => ({ default: m.RightSidebar }))
);
import type { AppView } from './components/layout/Sidebar';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';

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
  const entriesLength = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    return sid ? (state.chat.entries[sid]?.length ?? 0) : 0;
  });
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
  const settingsConfig = useSelector((state: RootState) => state.settings.config);
  const settingsLoading = useSelector((state: RootState) => state.settings.loading);
  const onboardingDismissed = useSelector((state: RootState) => Boolean(state.settings.onboardingDismissed));
  const onboardingReplaying = useSelector((state: RootState) => Boolean(state.settings.onboardingReplaying));
  const defaultModel = settingsConfig?.default_model || '';
  const hasUsableProvider = settingsConfig ? hasConfiguredProvider(settingsConfig) : true;
  const showOnboarding = Boolean(
    settingsConfig &&
      !settingsLoading &&
      (onboardingReplaying || (!hasUsableProvider && !onboardingDismissed)),
  );
  const appearance = useSelector((state: RootState) => state.settings.appearance);
  const themePreset = useSelector((state: RootState) => state.settings.themePreset);
  const fontPreset = useSelector((state: RootState) => state.settings.fontPreset);
  const fontSize = useSelector((state: RootState) => state.settings.fontSize);
  const settingsIsOpen = useSelector((state: RootState) => state.settings.isOpen);
  
  const activeProjectId = useSelector((state: RootState) => state.project.activeProjectId);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const projects = useSelector((state: RootState) => state.project.projects);
  const sessionTitle = useSelector((state: RootState) => getActiveSessionTitle(state.project));
  const unreadCronSessions = useSelector((state: RootState) => state.schedules.unreadSessions);
  const latestCronToast = useSelector((state: RootState) => state.schedules.latestToast);

  const [activeTab, setActiveTab] = useState<'code' | 'write'>('code');
  const [activeView, setActiveView] = useState<AppView>('chat');
  const activeViewRef = useRef<AppView>(activeView);
  activeViewRef.current = activeView;
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [rightSidebarExpanded, setRightSidebarExpanded] = useState(false);
  const [rightSidebarOpenRequest, setRightSidebarOpenRequest] =
    useState<RightSidebarOpenRequest | null>(null);
  const rightSidebarSeqRef = useRef(0);

  const continueWorkflowInChat = useCallback((entry: WorkflowLibraryEntry) => {
    const text = `/workflow edit ${entry.workflow_id}`;
    if (activeSessionId) {
      setSessionDraft(activeSessionId, text);
    }
    setActiveView('chat');
    window.dispatchEvent(new CustomEvent('agverse:composer-prefill', { detail: text }));
  }, [activeSessionId]);

  // When a session is selected (via sidebar click), auto-switch to chat view.
  // This handles the case where the user was on Agents/Workflows view and
  // then clicked a session — the chat should take over the main area.
  useEffect(() => {
    if (activeSessionId) {
      setActiveView("chat");
    }
  }, [activeSessionId]);

  useEffect(() => {
    if (onboardingReplaying) {
      setActiveView("chat");
    }
  }, [onboardingReplaying]);

  useEffect(() => {
    const handleOpenRightSidebar = (e: Event) => {
      const customEvent = e as CustomEvent<{
        tab?: RightSidebarTab;
        filePath?: string;
        section?: string;
        artifactPath?: string;
        artifactName?: string;
        __replayed?: boolean;
      }>;
      if (customEvent.detail?.__replayed) return;
      if (customEvent.detail) {
        rightSidebarSeqRef.current += 1;
        setRightSidebarOpenRequest({
          tab: customEvent.detail.tab,
          filePath: customEvent.detail.filePath,
          section: customEvent.detail.section,
          artifactPath: customEvent.detail.artifactPath,
          artifactName: customEvent.detail.artifactName,
          seq: rightSidebarSeqRef.current,
        });
      }
      setRightSidebarExpanded(true);
    };
    window.addEventListener('open-right-sidebar', handleOpenRightSidebar);
    return () => window.removeEventListener('open-right-sidebar', handleOpenRightSidebar);
  }, []);

  const { sidebarRef: leftSidebarRef, onMouseDown: startLeftDrag } = useResizableSidebar(260, 200, 600, 'left');
  const { sidebarRef: rightSidebarRef, onMouseDown: startRightDrag } = useResizableSidebar(550, 300, 1200, 'right');

  const { scrollRef, contentRef, scrollToBottom, isAtBottom } = useAutoScroll<HTMLDivElement, HTMLDivElement>({
    deps: [entriesLength, activeSessionId],
    isProcessing,
  });

  useAgentEventListener();
  usePreviewEvents();
  usePreviewToolHandler();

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

  const runId = useSelector((state: RootState) => {
    const sid = state.project.activeSessionId;
    return sid ? (state.chat.runId[sid] ?? null) : null;
  });
  
  useKeyboardShortcuts({ isProcessing, runId, sessionId: activeSessionId });
  useWindowShow();
  useVisibilityResync();

  const projectsLoaded = projects.length > 0;
  useSessionLoader({
    projectsLoaded,
    activeProjectId,
    activeSessionId,
    scrollToBottom,
  });

  // Track pending approvals — scroll to bottom when a new one appears
  const pendingApprovalCount = useSelector(selectPendingApprovalCount);
  const hasActivePendingApproval = useSelector(selectHasActivePendingApproval);
  const pendingApprovals = useSelector(selectPendingApprovals);
  const [approvalQueueIdx, setApprovalQueueIdx] = useState(0);
  const clampedApprovalIdx = pendingApprovals.length > 0
    ? Math.min(approvalQueueIdx, pendingApprovals.length - 1)
    : 0;
  const activePendingApproval = pendingApprovals[clampedApprovalIdx] ?? null;
  const hasActivePendingClarification = useSelector(selectHasActivePendingClarification);
  const activePendingClarification = useSelector(
    selectActivePendingClarification,
    pendingClarificationEqual
  );
  const pendingSteerCount = useSelector(selectPendingSteerCount);
  const viewingSubagentPath = useSelector(selectViewingSubagentPath, shallowEqual);

  const activeSubagentId = viewingSubagentPath.length > 0 ? viewingSubagentPath[viewingSubagentPath.length - 1].id : null;
  const activeSubagent = useSelector((state: RootState) =>
    activeSubagentId ? selectSubagentById(state, activeSubagentId) : undefined
  );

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

  // When a session is opened/switched, force-stick to the bottom. This pins the
  // view through the async reflows (markdown, code blocks, tool calls) that happen
  // as a loaded session renders, so the latest message — and its copy icon — lands
  // fully in view. Covers both sync cache restore and async backend resume.
  // When returning to the main chat from a subagent detail view, scroll to bottom.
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

  const prevSessionIdRef = useRef<string | null | undefined>(activeSessionId);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (prevSessionIdRef.current !== activeSessionId) {
      prevSessionIdRef.current = activeSessionId;
      if (activeSessionId) {
        timer = setTimeout(() => scrollToBottom('auto'), 100);
      }
    }
    return () => {
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [activeSessionId, scrollToBottom]);

  const handleAbort = useCallback(() => {
    if (!activeSessionId) return;
    flushSessionLiveStreamsToRedux(dispatch, activeSessionId);
    dispatch(agentAborted({ sessionId: activeSessionId }));
    invoke('abort_agent', { runId, sessionId: activeSessionId }).catch((e) =>
      console.error('Failed to abort agent:', e)
    );
  }, [dispatch, runId, activeSessionId]);

  const handleSteer = useCallback(async (message: string) => {
    if (!runId || !message.trim() || !activeSessionId) return;
    const steerId = crypto.randomUUID();
    dispatch(steerMessageQueued({ sessionId: activeSessionId, steerId, text: message.trim() }));
    try {
      await invoke('steer_run', { runId, steerId, message: message.trim() });
    } catch (e) {
      console.error('Failed to steer run:', e);
      dispatch(steerMessageCancelled({ sessionId: activeSessionId, steerId }));
    }
  }, [runId, dispatch, activeSessionId]);

  const handleBtwQuery = useCallback(async (question: string) => {
    if (!activeSessionId) return;
    try {
      const id = await invoke<string>('btw_query', { sessionId: activeSessionId, question });
      dispatch(btwAsked({ sessionId: activeSessionId, id, question }));
    } catch (e) {
      console.error('btw_query failed:', e);
    }
  }, [activeSessionId, dispatch]);

  useEffect(() => {
    dispatch(fetchConfig());
    dispatch(fetchProjects());
    dispatch(fetchAgents());
    dispatch(fetchCronDashboard());
  }, [dispatch]);

  // Global push listeners for scheduled task lifecycle events & generated sessions
  useEffect(() => {
    let disposed = false;
    let refreshTimer: ReturnType<typeof setTimeout> | null = null;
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
          setTimeout(() => scrollToBottom('smooth'), 100);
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
      for (const fn of unlisteners) fn();
    };
  }, [dispatch, store, scrollToBottom]);

  // Clear unread indicator and refresh messages from SQLite whenever the user opens
  // a scheduled task chat that received new background runs while inactive.
  useEffect(() => {
    if (activeView !== 'chat' || !activeSessionId) return;
    if ((unreadCronSessions[activeSessionId] ?? 0) > 0) {
      dispatch(markCronSessionRead(activeSessionId));
      dispatch(resumeSession({ sessionId: activeSessionId, force: true })).then(() => {
        setTimeout(() => scrollToBottom('auto'), 100);
      });
    }
  }, [activeView, activeSessionId, unreadCronSessions, dispatch, scrollToBottom]);

  // Auto-dismiss floating scheduled-run toast after 8 seconds
  useEffect(() => {
    if (!latestCronToast) return;
    const timer = setTimeout(() => {
      dispatch(dismissCronToast());
    }, 8000);
    return () => clearTimeout(timer);
  }, [latestCronToast, dispatch]);

  const handleSend = useCallback(
    async (payload: SendPayload | string) => {
      const currentCfg = store.getState().settings.config;
      if (currentCfg && !hasConfiguredProvider(currentCfg)) {
        dispatch(openOnboarding());
        return;
      }
      const msg = typeof payload === 'string' ? payload : payload.text;
      const pendingImages = typeof payload === 'string' ? undefined : payload.images;
      const agentMentions = typeof payload === 'string' ? undefined : payload.agentMentions;
      const workflowMentions = typeof payload === 'string' ? undefined : payload.workflowMentions;
      const trimmed = msg.trim();
      const isGoalClear =
        trimmed === '/goal clear' ||
        trimmed === '/goal stop' ||
        trimmed === '/goal cancel' ||
        trimmed === '/goal off';

      // /goal clear: drop session pin without starting a Run.
      if (isGoalClear) {
        const sessionId = activeSessionId;
        if (!sessionId) return;
        dispatch(goalCleared({ sessionId }));
        try {
          await invoke('clear_session_goal', { sessionId });
        } catch (e) {
          console.error('Failed to clear session goal:', e);
        }
        return;
      }

      const isPlanClear =
        trimmed === '/plan clear' ||
        trimmed === '/plan cancel' ||
        trimmed === '/plan stop';
      if (isPlanClear) {
        const sessionId = activeSessionId;
        if (!sessionId) return;
        try {
          const dto = await invoke<{
            items: { id: string; description: string; status: string }[];
            parked: { id: string; title: string; completed: number; total: number; updated_at: string }[];
            active_plan_id?: string | null;
            active_plan_title?: string | null;
          }>('clear_session_plans', { sessionId });
          dispatch(
            plansHydrated({
              sessionId,
              items: (dto.items ?? []) as import('./features/chat/types').TodoItem[],
              parked: dto.parked ?? [],
              activePlanId: dto.active_plan_id ?? null,
              activePlanTitle: dto.active_plan_title ?? null,
            }),
          );
        } catch (e) {
          console.error('Failed to clear session plans:', e);
        }
        return;
      }

      if (trimmed === '/plan park' || trimmed === '/plan pause') {
        const sessionId = activeSessionId;
        if (!sessionId) return;
        try {
          const dto = await invoke<{
            items: { id: string; description: string; status: string }[];
            parked: { id: string; title: string; completed: number; total: number; updated_at: string }[];
            active_plan_id?: string | null;
            active_plan_title?: string | null;
          }>('cancel_session_plan', { sessionId, planId: null });
          dispatch(
            plansHydrated({
              sessionId,
              items: (dto.items ?? []) as import('./features/chat/types').TodoItem[],
              parked: dto.parked ?? [],
              activePlanId: dto.active_plan_id ?? null,
              activePlanTitle: dto.active_plan_title ?? null,
            }),
          );
        } catch (e) {
          console.error('Failed to park session plan:', e);
        }
        return;
      }

      if (trimmed === '/compact' || trimmed.startsWith('/compact ')) {
        const sessionId = activeSessionId;
        if (!sessionId) return;
        const focus = trimmed.length > '/compact'.length ? trimmed.slice('/compact'.length).trim() : '';
        try {
          const res = await invoke<{
            strategy: string;
            tokens_before: number;
            tokens_after: number;
            compacted: boolean;
          }>('compact_session_context', {
            sessionId,
            focus: focus || null,
          });
          if (res.compacted) {
            dispatch(
              sessionCompacted({
                sessionId,
                strategy: res.strategy,
                tokensBefore: res.tokens_before,
                tokensAfter: res.tokens_after,
              }),
            );
          } else {
            dispatch(
              sessionCompacted({
                sessionId,
                strategy: res.strategy,
                tokensBefore: res.tokens_before,
                tokensAfter: res.tokens_after,
                code: 'context_already_compact',
                summary:
                  res.tokens_after > 0
                    ? `Context is already compact (${res.tokens_after.toLocaleString()} tokens).`
                    : 'No conversation history to compact.',
              }),
            );
          }
        } catch (e) {
          dispatch(
            sessionCompacted({
              sessionId,
              strategy: 'error',
              tokensBefore: 0,
              tokensAfter: 0,
              code: 'context_compact_error',
              severity: 'warning',
              summary: typeof e === 'string' ? e : String(e),
            }),
          );
        }
        return;
      }

      if (!trimmed && !(pendingImages && pendingImages.length > 0)) return;

      let sessionId = activeSessionId;
      let isNewSession = false;
      if (!sessionId) {
        if (!activeProjectId) {
          console.error('No active project to create session in');
          return;
        }
        try {
          const result = await dispatch(createSession(activeProjectId));
          if (!createSession.fulfilled.match(result)) {
            console.error('Failed to create session');
            return;
          }
          sessionId = result.payload.session.id;
          isNewSession = true;
        } catch (e) {
          console.error('Failed to create session:', e);
          return;
        }
      }

      if (store.getState().project.activeSessionId !== sessionId) {
        dispatch(setActiveSession(sessionId));
      }

      const optimisticImages = pendingImages?.map((img) => ({
        id: img.id,
        previewUrl: img.previewUrl,
        mimeType: img.mimeType,
      }));

      const hadPriorEntries = (store.getState().chat.entries[sessionId]?.length ?? 0) > 0;
      dispatch(userMessageSent({
        text: msg,
        model: defaultModel,
        sessionId,
        images: optimisticImages,
      }));
      scrollToBottom(hadPriorEntries ? 'smooth' : 'auto');

      const shouldRename = isNewSession || sessionTitle === 'New Session' || sessionTitle === '';
      if (shouldRename && sessionId && activeProjectId) {
        const previewSource = trimmed || (pendingImages?.length ? 'Image' : '');
        const preview = previewSource.slice(0, 30) + (previewSource.length > 30 ? '...' : '');
        if (preview) {
          dispatch(renameSession({ sessionId, projectId: activeProjectId, newTitle: preview }));
        }
      }

      try {
        const result = await invoke<{
          run_id: string;
          prompt_id?: string | null;
          images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
        }>(
          'send_message',
          {
            message: msg,
            sessionId,
            model: defaultModel,
            images: pendingImages?.map((img) => ({
              mime_type: img.mimeType,
              data_base64: img.dataBase64,
            })),
            agentMentions,
            workflowMentions,
          },
        );
        dispatch(runIdSet({
          runId: result.run_id,
          sessionId,
          promptId: result.prompt_id ?? undefined,
          images: result.images?.map((img, idx) => ({
            id: optimisticImages?.[idx]?.id,
            previewUrl: optimisticImages?.[idx]?.previewUrl,
            mimeType: img.mime_type,
            path: img.path,
            url: img.url,
            sha256: img.sha256,
          })),
        }));
      } catch (e) {
        console.error('Invoke error:', e);
        dispatch(sendFailed({ sessionId, error: String(e) }));
      }
    },
    [dispatch, activeProjectId, activeSessionId, sessionTitle, scrollToBottom, defaultModel, store]
  );

  const handleRetry = useCallback(
    async (entryId: string, editedText?: string) => {
      const entries = store.getState().chat.entries[activeSessionId ?? ''] ?? [];
      const entry = entries.find((e) => e.id === entryId);
      if (!entry) return;
      const msg = editedText ?? entry.text ?? '';
      const entryImages = entry.images ?? [];
      if ((!msg.trim() && entryImages.length === 0) || !activeSessionId) return;

      if (store.getState().project.activeSessionId !== activeSessionId) {
        dispatch(setActiveSession(activeSessionId));
      }

      // Use the currently selected model (same as send), not the original prompt's.
      // That way switching models in the picker and hitting retry actually switches.
      const model = defaultModel;
      // Append-only: keep prior turns and send the same (or edited) text as a new prompt.
      // Reuse persisted attachment refs (path / agverse:// url) so images are included.
      const optimisticImages = entryImages.map((img) => ({
        id: img.id,
        previewUrl: img.previewUrl,
        mimeType: img.mimeType,
        path: img.path,
        url: img.url,
        sha256: img.sha256,
      }));
      dispatch(userMessageSent({
        text: msg,
        model,
        sessionId: activeSessionId,
        images: optimisticImages.length ? optimisticImages : undefined,
      }));
      scrollToBottom('smooth');

      try {
        const result = await invoke<{
          run_id: string;
          prompt_id?: string | null;
          images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
        }>(
          'send_message',
          {
            message: msg,
            sessionId: activeSessionId,
            model,
            images: entryImages.length
              ? entryImages.map((img) => ({
                  mime_type: img.mimeType,
                  path: img.path,
                  url: img.url,
                }))
              : undefined,
          },
        );
        dispatch(runIdSet({
          runId: result.run_id,
          sessionId: activeSessionId,
          promptId: result.prompt_id ?? undefined,
          images: result.images?.map((img, idx) => ({
            id: optimisticImages[idx]?.id,
            previewUrl: optimisticImages[idx]?.previewUrl,
            mimeType: img.mime_type,
            path: img.path,
            url: img.url,
            sha256: img.sha256,
          })),
        }));
      } catch (e) {
        console.error('Retry invoke error:', e);
        dispatch(sendFailed({ sessionId: activeSessionId, error: String(e) }));
      }
    },
    [dispatch, activeSessionId, store, scrollToBottom, defaultModel]
  );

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
    setRightSidebarExpanded((prev) => !prev);
  }, []);

  const handleCloseRightSidebar = useCallback(() => {
    setRightSidebarExpanded(false);
  }, []);

  return (
    <div className="app-container">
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
            activeTab={activeTab}
            onTabChange={setActiveTab}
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
            onToggleRightSidebar={activeView === "chat" ? handleToggleRightSidebar : undefined}
            hideTitle={activeView !== "chat" || showOnboarding}
          />

          {activeView === "agents" ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading agents...</div>}>
              <AgentsPage />
            </Suspense>
          ) : activeView === "workflows" ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading workflow editor...</div>}>
              <WorkflowEditor onContinueInChat={continueWorkflowInChat} />
            </Suspense>
          ) : activeView === "schedules" ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading scheduled tasks...</div>}>
              <SchedulesPage onOpenSession={handleOpenScheduledSession} />
            </Suspense>
          ) : showOnboarding ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading setup…</div>}>
              <OnboardingView />
            </Suspense>
          ) : viewingSubagentPath.length > 0 && activeSubagent ? (
            <Suspense fallback={<div style={LAZY_FALLBACK_STYLE}>Loading subagent...</div>}>
              <SubagentDetailPage
                subagent={activeSubagent}
                isProcessing={isProcessing}
                defaultModel={defaultModel}
              />
            </Suspense>
          ) : (isResuming || (activeSessionId && !isSessionHydrated && activeSessionHasPersistedMessages)) && entriesLength === 0 ? (
            <SessionLoader />
          ) : entriesLength === 0 ? (
            <EmptyState onSend={handleSend} />
          ) : (
            <ChatArea
              entryIds={entryIds}
              defaultModel={defaultModel}
              isProcessing={isProcessing}
              scrollRef={scrollRef}
              contentRef={contentRef}
              isAtBottom={isAtBottom}
              scrollToBottom={scrollToBottom}
              handleRetry={handleRetry}
              onSend={handleSend}
            />
          )}

          {activeView === "chat" && !showOnboarding && (
            <div className="chat-input-wrapper-relative" style={CHAT_INPUT_WRAPPER_STYLE}>
              <ChatInput
                isProcessing={isProcessing}
                onSend={handleSend}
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
                    ? "Connect a model provider above to start chatting"
                    : isResuming
                    ? "Resuming session..."
                    : hasActivePendingApproval
                    ? "Awaiting approval..."
                    : hasActivePendingClarification
                    ? "Awaiting your clarification..."
                    : "the input chat is disabled for the subagent"
                }
              />
              {activePendingApproval && (
                <div className="approval-overlay-container">
                  <ApprovalBlockUI
                    block={activePendingApproval}
                    isOverlay={true}
                    queueIndex={clampedApprovalIdx}
                    queueTotal={pendingApprovals.length}
                    onQueueNavigate={setApprovalQueueIdx}
                  />
                </div>
              )}
              {!activePendingApproval && activePendingClarification && (
                <div className="approval-overlay-container">
                  <ClarificationOverlay block={activePendingClarification} isOverlay={true} />
                </div>
              )}
            </div>
          )}
        </main>
        
        {activeView === "chat" && rightSidebarExpanded && <div className="resizer-handle" onMouseDown={startRightDrag} />}
        {activeView === "chat" && rightSidebarExpanded && (
          <Suspense fallback={null}>
            <RightSidebar
              sidebarRef={rightSidebarRef}
              isExpanded={rightSidebarExpanded}
              onToggle={handleCloseRightSidebar}
              openRequest={rightSidebarOpenRequest}
            />
          </Suspense>
        )}
      </div>
      {latestCronToast && (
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
                handleOpenScheduledSession(
                  latestCronToast.session_id,
                  latestCronToast.project_id,
                )
              }
            >
              Open Chat →
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export default App;
