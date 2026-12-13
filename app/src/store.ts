import { configureStore, createListenerMiddleware, isAnyOf } from '@reduxjs/toolkit';
import chatReducer, { agentEventsBatch, resyncRun, clearPendingGap, userMessageSent } from './features/chat/chatSlice';
import settingsReducer, {
  upsertProvider,
  deleteProvider,
  updateProvider,
  setAppearance,
  saveConfig,
  upsertMcpServer,
  deleteMcpServer,
  toggleMcpServer,
} from './features/settings/settingsSlice';
import projectReducer, { findProjectIdForSession, fetchProjectSessions, touchSessionActivity } from './features/project/projectSlice';
import agentReducer from './features/agents/agentSlice';
import workflowReducer from './features/workflow/workflowSlice';
import previewReducer, { openPreviewPanel, previewOpenedFromTool } from './features/preview/previewSlice';
import schedulesReducer from './features/schedules/schedulesSlice';
import type { PreviewDescriptor } from './features/preview/previewApi';

function tryParsePreviewResult(result: string): PreviewDescriptor | null {
  try {
    const parsed = JSON.parse(result) as PreviewDescriptor;
    if (parsed?.id && parsed?.url) {
      return parsed;
    }
  } catch {
    // not JSON
  }
  return null;
}

const listenerMiddleware = createListenerMiddleware();

listenerMiddleware.startListening({
  actionCreator: userMessageSent,
  effect: (action, listenerApi) => {
    const sessionId = action.payload.sessionId;
    if (sessionId) {
      listenerApi.dispatch(touchSessionActivity({ sessionId }));
    }
  },
});

listenerMiddleware.startListening({
  actionCreator: agentEventsBatch,
  effect: async (action, listenerApi) => {
    const state = listenerApi.getState() as RootState;
    for (const [runId, gap] of Object.entries(state.chat.pendingGapByRun)) {
      if (!state.chat.resyncingByRun[runId]) {
        listenerApi.dispatch(clearPendingGap(runId));
        listenerApi.dispatch(resyncRun({ runId, fromSeq: gap.fromSeq }));
      }
    }

    const events = action.payload;
    let completionProjectIds: Set<string> | null = null;

    for (const raw of events) {
      if (typeof raw !== 'object' || raw === null) continue;
      const record = raw as Record<string, unknown>;
      const eventName = record.event as string | undefined;

      // Handle `preview` tool completion directly here (eliminates duplicate Tauri `listen('agent-event')`).
      if (
        eventName === 'tool_ended'
        && record.name === 'preview'
        && !record.is_error
        && typeof record.result === 'string'
        && record.result.length > 0
      ) {
        const descriptor = tryParsePreviewResult(record.result);
        if (descriptor) {
          listenerApi.dispatch(previewOpenedFromTool(descriptor));
          listenerApi.dispatch(openPreviewPanel());
          window.dispatchEvent(
            new CustomEvent('open-right-sidebar', { detail: { tab: 'preview' } }),
          );
        }
        continue;
      }

      if (eventName === 'run_completed' || eventName === 'run_cancelled' || eventName === 'run_failed') {
        const currentState = listenerApi.getState() as RootState;
        const runId = record.run_id as string | undefined;
        const sessionId =
          (record.session_id as string | undefined)
          || (runId ? currentState.chat.runIdToSessionId?.[runId] : undefined)
          || currentState.project.activeSessionId
          || undefined;
        if (!sessionId) continue;
        const projectId =
          findProjectIdForSession(currentState.project.sessions, sessionId)
          ?? currentState.project.activeProjectId;
        if (projectId) {
          (completionProjectIds ??= new Set()).add(projectId);
        }
      }
    }

    if (completionProjectIds) {
      for (const projectId of completionProjectIds) {
        listenerApi.dispatch(fetchProjectSessions({ projectId, force: true }));
      }
    }
  },
});

const isConfigPersistingAction = isAnyOf(
  upsertProvider,
  deleteProvider,
  updateProvider,
  setAppearance,
  upsertMcpServer,
  deleteMcpServer,
  toggleMcpServer,
);

listenerMiddleware.startListening({
  matcher: isConfigPersistingAction,
  effect: async (_, listenerApi) => {
    const state = listenerApi.getState() as RootState;
    if (state.settings.config) {
      listenerApi.dispatch(saveConfig(state.settings.config));
    }
  },
});

export const store = configureStore({
  reducer: {
    chat: chatReducer,
    settings: settingsReducer,
    project: projectReducer,
    agents: agentReducer,
    workflow: workflowReducer,
    preview: previewReducer,
    schedules: schedulesReducer,
  },
  middleware: (getDefaultMiddleware) =>
    getDefaultMiddleware({
      // Disable deep per-dispatch recursive store walks in dev — streaming
      // dispatches up to 60 batches/sec over large chat/prompt histories.
      immutableCheck: false,
      serializableCheck: false,
    }).prepend(listenerMiddleware.middleware),
});

export type RootState = ReturnType<typeof store.getState>;
export type AppDispatch = typeof store.dispatch;
