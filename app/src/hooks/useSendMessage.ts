import { useCallback, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useStore } from 'react-redux';
import type { RootState } from '../store';
import { useAppDispatch } from './useAppDispatch';
import {
  userMessageSent,
  agentAborted,
  sendFailed,
  runIdSet,
  steerMessageQueued,
  steerMessageCancelled,
  messageQueued,
  queuedMessagePrepended,
  queuedMessageRemoved,
  btwAsked,
  goalCleared,
  plansHydrated,
  sessionCompacted,
} from '../features/chat/chatSlice';
import type { QueuedMessage, TodoItem } from '../features/chat/types';
import {
  createSession,
  renameSession,
  setActiveSession,
} from '../features/project/projectSlice';
import { openOnboarding } from '../features/settings/settingsSlice';
import { hasConfiguredProvider } from '../features/settings/providerReadiness';
import { flushSessionLiveStreamsToRedux } from './useAgentEventListener';
import { getActiveSessionTitle } from '../utils/chatUtils';
import type { SendPayload } from '../components/chat/imageAttachments';

function isLocalSlashCommand(trimmed: string): boolean {
  return (
    trimmed === '/goal clear' ||
    trimmed === '/goal stop' ||
    trimmed === '/goal cancel' ||
    trimmed === '/goal off' ||
    trimmed === '/plan clear' ||
    trimmed === '/plan cancel' ||
    trimmed === '/plan stop' ||
    trimmed === '/plan park' ||
    trimmed === '/plan pause' ||
    trimmed === '/compact' ||
    trimmed.startsWith('/compact ')
  );
}

function findSessionProjectAndTitle(
  state: RootState,
  sessionId: string | null,
): { projectId: string | null; title: string } {
  if (!sessionId) {
    return {
      projectId: state.project.activeProjectId,
      title: getActiveSessionTitle(state.project),
    };
  }
  for (const [projectId, list] of Object.entries(state.project.sessions)) {
    const found = list.find((s) => s.id === sessionId);
    if (found) {
      return { projectId, title: found.title ?? '' };
    }
  }
  return {
    projectId: state.project.activeProjectId,
    title: sessionId === state.project.activeSessionId ? getActiveSessionTitle(state.project) : '',
  };
}

/**
 * Permanently stable chat action callbacks (`handleSend`, `handleQueueMessage`,
 * `handleSendQueuedNow`, `handleRetry`, `handleAbort`, `handleSteer`,
 * `handleBtwQuery`).
 *
 * Reads active session, project, model, title, and runId from `store.getState()`
 * on invocation so memoized children (`ChatArea`, `ChatInput`, `EmptyState`,
 * `LazyEntry`) never break `React.memo` on session/model/runId changes.
 */
export function useSendMessage(scrollToBottom: (behavior?: ScrollBehavior) => void) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  // Pending interrupt-and-send items (for queued messages with images/mentions or
  // before `runId` is assigned) that wait for the aborted run to terminate.
  const pendingInterruptRef = useRef<
    Map<string, { item: QueuedMessage; fallbackTimer: ReturnType<typeof setTimeout> | null }>
  >(new Map());

  const clearPendingInterrupt = useCallback((sessionId: string) => {
    const entry = pendingInterruptRef.current.get(sessionId);
    if (!entry) return;
    if (entry.fallbackTimer !== null) clearTimeout(entry.fallbackTimer);
    pendingInterruptRef.current.delete(sessionId);
  }, []);

  const handleAbort = useCallback(() => {
    const state = store.getState();
    const activeSessionId = state.project.activeSessionId;
    if (!activeSessionId) return;
    clearPendingInterrupt(activeSessionId);
    const runId = state.chat.runId[activeSessionId] ?? null;
    flushSessionLiveStreamsToRedux(dispatch, activeSessionId);
    dispatch(agentAborted({ sessionId: activeSessionId }));
    invoke('abort_agent', { runId, sessionId: activeSessionId }).catch((e) =>
      console.error('Failed to abort agent:', e),
    );
  }, [clearPendingInterrupt, dispatch, store]);

  const handleSteer = useCallback(async (message: string) => {
    const state = store.getState();
    const activeSessionId = state.project.activeSessionId;
    const runId = activeSessionId ? (state.chat.runId[activeSessionId] ?? null) : null;
    if (!runId || !message.trim() || !activeSessionId) return;
    const steerId = crypto.randomUUID();
    dispatch(steerMessageQueued({ sessionId: activeSessionId, steerId, text: message.trim() }));
    try {
      await invoke('steer_run', { runId, steerId, message: message.trim() });
    } catch (e) {
      console.error('Failed to steer run:', e);
      dispatch(steerMessageCancelled({ sessionId: activeSessionId, steerId }));
    }
  }, [dispatch, store]);

  const handleBtwQuery = useCallback(async (question: string) => {
    const activeSessionId = store.getState().project.activeSessionId;
    if (!activeSessionId) return;
    try {
      const id = await invoke<string>('btw_query', { sessionId: activeSessionId, question });
      dispatch(btwAsked({ sessionId: activeSessionId, id, question }));
    } catch (e) {
      console.error('btw_query failed:', e);
    }
  }, [dispatch, store]);

  const sendToSession = useCallback(
    async (
      targetSessionId: string | null,
      payload: string | SendPayload,
      options?: { focusSession?: boolean },
    ) => {
      const focusSession = options?.focusSession !== false;
      const state = store.getState();
      const currentCfg = state.settings.config;
      if (currentCfg && !hasConfiguredProvider(currentCfg)) {
        dispatch(openOnboarding());
        return;
      }
      const resolvedTargetId = targetSessionId ?? state.project.activeSessionId;
      const { projectId: targetProjectId, title: sessionTitle } = findSessionProjectAndTitle(
        state,
        resolvedTargetId,
      );
      const defaultModel = state.settings.config?.default_model || '';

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

      if (isGoalClear) {
        if (!resolvedTargetId) return;
        dispatch(goalCleared({ sessionId: resolvedTargetId }));
        try {
          await invoke('clear_session_goal', { sessionId: resolvedTargetId });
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
        if (!resolvedTargetId) return;
        try {
          const dto = await invoke<{
            items: { id: string; description: string; status: string }[];
            parked: { id: string; title: string; completed: number; total: number; updated_at: string }[];
            active_plan_id?: string | null;
            active_plan_title?: string | null;
          }>('clear_session_plans', { sessionId: resolvedTargetId });
          dispatch(
            plansHydrated({
              sessionId: resolvedTargetId,
              items: (dto.items ?? []) as TodoItem[],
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
        if (!resolvedTargetId) return;
        try {
          const dto = await invoke<{
            items: { id: string; description: string; status: string }[];
            parked: { id: string; title: string; completed: number; total: number; updated_at: string }[];
            active_plan_id?: string | null;
            active_plan_title?: string | null;
          }>('cancel_session_plan', { sessionId: resolvedTargetId, planId: null });
          dispatch(
            plansHydrated({
              sessionId: resolvedTargetId,
              items: (dto.items ?? []) as TodoItem[],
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
        if (!resolvedTargetId) return;
        const focus = trimmed.length > '/compact'.length ? trimmed.slice('/compact'.length).trim() : '';
        try {
          const res = await invoke<{
            strategy: string;
            tokens_before: number;
            tokens_after: number;
            compacted: boolean;
          }>('compact_session_context', {
            sessionId: resolvedTargetId,
            focus: focus || null,
          });
          if (res.compacted) {
            dispatch(
              sessionCompacted({
                sessionId: resolvedTargetId,
                strategy: res.strategy,
                tokensBefore: res.tokens_before,
                tokensAfter: res.tokens_after,
              }),
            );
          } else {
            dispatch(
              sessionCompacted({
                sessionId: resolvedTargetId,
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
              sessionId: resolvedTargetId,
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

      let sessionId = resolvedTargetId;
      let isNewSession = false;
      if (!sessionId) {
        if (!targetProjectId) {
          console.error('No active project to create session in');
          return;
        }
        try {
          const result = await dispatch(createSession(targetProjectId));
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

      if (focusSession && store.getState().project.activeSessionId !== sessionId) {
        dispatch(setActiveSession(sessionId));
      }

      const optimisticImages = pendingImages?.map((img) => ({
        id: img.id,
        previewUrl: img.previewUrl,
        mimeType: img.mimeType,
      }));

      const hadPriorEntries = (store.getState().chat.entries[sessionId]?.length ?? 0) > 0;
      dispatch(
        userMessageSent({
          text: msg,
          model: defaultModel,
          sessionId,
          images: optimisticImages,
        }),
      );
      if (focusSession || store.getState().project.activeSessionId === sessionId) {
        scrollToBottom(hadPriorEntries ? 'smooth' : 'auto');
      }

      const shouldRename = isNewSession || sessionTitle === 'New Session' || sessionTitle === '';
      if (shouldRename && sessionId && targetProjectId) {
        const previewSource = trimmed || (pendingImages?.length ? 'Image' : '');
        const preview = previewSource.slice(0, 30) + (previewSource.length > 30 ? '...' : '');
        if (preview) {
          dispatch(renameSession({ sessionId, projectId: targetProjectId, newTitle: preview }));
        }
      }

      try {
        const result = await invoke<{
          run_id: string;
          prompt_id?: string | null;
          images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
        }>('send_message', {
          message: msg,
          sessionId,
          model: defaultModel,
          images: pendingImages?.map((img) => ({
            mime_type: img.mimeType,
            data_base64: img.dataBase64,
          })),
          agentMentions,
          workflowMentions,
        });
        dispatch(
          runIdSet({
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
          }),
        );
      } catch (e) {
        console.error('Invoke error:', e);
        dispatch(sendFailed({ sessionId, error: String(e) }));
      }
    },
    [dispatch, store, scrollToBottom],
  );

  const handleSend = useCallback(
    async (payload: string | SendPayload) => {
      const activeSessionId = store.getState().project.activeSessionId;
      await sendToSession(activeSessionId, payload, { focusSession: true });
    },
    [sendToSession, store],
  );

  const handleQueueMessage = useCallback(
    (payload: SendPayload) => {
      const state = store.getState();
      const activeSessionId = state.project.activeSessionId;
      if (!activeSessionId) return;
      const trimmed = payload.text.trim();
      const hasImages = Boolean(payload.images && payload.images.length > 0);
      if (!trimmed && !hasImages) return;
      dispatch(
        messageQueued({
          sessionId: activeSessionId,
          text: trimmed,
          images: hasImages ? payload.images : undefined,
          agentMentions: payload.agentMentions,
          workflowMentions: payload.workflowMentions,
        }),
      );
    },
    [dispatch, store],
  );

  const handleSendQueuedNow = useCallback(
    async (queuedId: string) => {
      const state = store.getState();
      const activeSessionId = state.project.activeSessionId;
      if (!activeSessionId) return;
      const list = state.chat.queuedMessages?.[activeSessionId];
      const item = list?.find((m) => m.id === queuedId);
      if (!item) return;

      const isProcessing = Boolean(state.chat.processing[activeSessionId]);
      const runId = state.chat.runId[activeSessionId] ?? null;

      dispatch(queuedMessageRemoved({ sessionId: activeSessionId, id: queuedId, keepBlobUrls: true }));

      const asSendPayload: SendPayload = {
        text: item.text,
        images: item.images,
        agentMentions: item.agentMentions,
        workflowMentions: item.workflowMentions,
      };

      // Session is idle (e.g. after Stop/Esc or error) → send directly as next turn.
      if (!isProcessing) {
        await sendToSession(activeSessionId, asSendPayload, { focusSession: true });
        return;
      }

      const trimmed = item.text.trim();
      const needsFullSend =
        Boolean(item.images?.length) ||
        Boolean(item.agentMentions?.length) ||
        Boolean(item.workflowMentions?.length) ||
        isLocalSlashCommand(trimmed) ||
        !runId;

      if (!needsFullSend && runId && trimmed) {
        // Explicit user confirmation to interrupt/steer the active run right now.
        const steerId = crypto.randomUUID();
        dispatch(steerMessageQueued({ sessionId: activeSessionId, steerId, text: trimmed }));
        scrollToBottom('smooth');
        try {
          await invoke('steer_run', { runId, steerId, message: trimmed });
          return;
        } catch (e) {
          console.error('Failed to steer run from queued message:', e);
          dispatch(steerMessageCancelled({ sessionId: activeSessionId, steerId }));
          const after = store.getState();
          const runAlreadyEnded =
            !after.chat.processing[activeSessionId] ||
            /terminal|no longer accepts steers|not found/i.test(String(e));
          if (runAlreadyEnded) {
            await sendToSession(activeSessionId, asSendPayload, { focusSession: true });
          } else {
            dispatch(queuedMessagePrepended({ sessionId: activeSessionId, item }));
          }
          return;
        }
      }

      // Queued message carries images/mentions/slash command (or runId not yet assigned):
      // cancel the active run cleanly, then send once the terminal event lands.
      const existingPending = pendingInterruptRef.current.get(activeSessionId);
      if (existingPending) {
        if (existingPending.fallbackTimer !== null) clearTimeout(existingPending.fallbackTimer);
        dispatch(queuedMessagePrepended({ sessionId: activeSessionId, item: existingPending.item }));
      }
      const fallbackTimer = setTimeout(() => {
        const pending = pendingInterruptRef.current.get(activeSessionId);
        if (!pending || pending.item.id !== item.id) return;
        pendingInterruptRef.current.delete(activeSessionId);
        void sendToSession(
          activeSessionId,
          {
            text: item.text,
            images: item.images,
            agentMentions: item.agentMentions,
            workflowMentions: item.workflowMentions,
          },
          { focusSession: true },
        );
      }, 350);
      pendingInterruptRef.current.set(activeSessionId, { item, fallbackTimer });

      flushSessionLiveStreamsToRedux(dispatch, activeSessionId);
      dispatch(agentAborted({ sessionId: activeSessionId }));
      invoke('abort_agent', { runId, sessionId: activeSessionId }).catch((e) =>
        console.error('Failed to abort agent before sending queued message:', e),
      );
    },
    [dispatch, scrollToBottom, sendToSession, store],
  );

  // Zero-render store subscription:
  // 1. Auto-drains the next queued message FIFO ONLY after a clean `run_completed`
  //    (when backend has already persisted the transcript). Manual Stop / Esc
  //    (`agentAborted` / `run_cancelled`) and failures (`run_failed`) do NOT drain.
  // 2. Dispatches any explicit interrupt-and-send queued item once the aborted run's
  //    terminal event arrives.
  useEffect(() => {
    let active = true;
    const drainingSessions = new Set<string>();
    const initialChat = store.getState().chat;
    let prevCompletedRef = initialChat.completedRunNonce;
    let prevTerminalRef = initialChat.terminalRunNonce;
    const seenCompleted = new Map<string, number>(
      Object.entries(initialChat.completedRunNonce ?? {}),
    );
    const seenTerminal = new Map<string, number>(
      Object.entries(initialChat.terminalRunNonce ?? {}),
    );

    const unsubscribe = store.subscribe(() => {
      if (!active) return;
      const chat = store.getState().chat;
      const completedMap = chat.completedRunNonce;
      const terminalMap = chat.terminalRunNonce;

      // Fast O(1) pointer check: skip 99.99% of dispatches.
      if (completedMap === prevCompletedRef && terminalMap === prevTerminalRef) {
        return;
      }

      if (terminalMap !== prevTerminalRef) {
        prevTerminalRef = terminalMap;
        if (terminalMap) {
          for (const [sid, nonce] of Object.entries(terminalMap)) {
            const prev = seenTerminal.get(sid) ?? 0;
            if (nonce <= prev) continue;
            seenTerminal.set(sid, nonce);
            const pending = pendingInterruptRef.current.get(sid);
            if (pending) {
              if (pending.fallbackTimer !== null) clearTimeout(pending.fallbackTimer);
              pendingInterruptRef.current.delete(sid);
              const { item } = pending;
              queueMicrotask(() => {
                if (!active) return;
                void sendToSession(
                  sid,
                  {
                    text: item.text,
                    images: item.images,
                    agentMentions: item.agentMentions,
                    workflowMentions: item.workflowMentions,
                  },
                  { focusSession: false },
                );
              });
            }
          }
        }
      }

      if (completedMap !== prevCompletedRef) {
        prevCompletedRef = completedMap;
        if (completedMap) {
          for (const [sid, nonce] of Object.entries(completedMap)) {
            const prev = seenCompleted.get(sid) ?? 0;
            if (nonce <= prev) continue;
            seenCompleted.set(sid, nonce);
            if (pendingInterruptRef.current.has(sid) || drainingSessions.has(sid)) continue;
            if (chat.processing[sid] || chat.isResuming[sid]) continue;
            const head = chat.queuedMessages?.[sid]?.[0];
            if (!head) continue;
            if (chat.editingQueuedMessageId?.[sid] === head.id) continue;

            drainingSessions.add(sid);
            queueMicrotask(() => {
              try {
                if (!active) return;
                const latest = store.getState().chat;
                if (latest.processing[sid] || latest.isResuming[sid]) return;
                const currentHead = latest.queuedMessages?.[sid]?.[0];
                if (!currentHead) return;
                if (latest.editingQueuedMessageId?.[sid] === currentHead.id) return;
                dispatch(
                  queuedMessageRemoved({
                    sessionId: sid,
                    id: currentHead.id,
                    keepBlobUrls: true,
                  }),
                );
                void sendToSession(
                  sid,
                  {
                    text: currentHead.text,
                    images: currentHead.images,
                    agentMentions: currentHead.agentMentions,
                    workflowMentions: currentHead.workflowMentions,
                  },
                  { focusSession: false },
                );
              } finally {
                drainingSessions.delete(sid);
              }
            });
          }
        }
      }
    });

    return () => {
      active = false;
      unsubscribe();
      for (const entry of pendingInterruptRef.current.values()) {
        if (entry.fallbackTimer !== null) clearTimeout(entry.fallbackTimer);
      }
      pendingInterruptRef.current.clear();
    };
  }, [dispatch, sendToSession, store]);

  const handleRetry = useCallback(
    async (entryId: string, editedText?: string) => {
      const state = store.getState();
      const activeSessionId = state.project.activeSessionId;
      if (!activeSessionId) return;
      const entries = state.chat.entries[activeSessionId] ?? [];
      const entry = entries.find((e) => e.id === entryId);
      if (!entry) return;
      const msg = editedText ?? entry.text ?? '';
      const entryImages = entry.images ?? [];
      if (!msg.trim() && entryImages.length === 0) return;

      const model = state.settings.config?.default_model || '';
      const optimisticImages = entryImages.map((img) => ({
        id: img.id,
        previewUrl: img.previewUrl,
        mimeType: img.mimeType,
        path: img.path,
        url: img.url,
        sha256: img.sha256,
      }));
      dispatch(
        userMessageSent({
          text: msg,
          model,
          sessionId: activeSessionId,
          images: optimisticImages.length ? optimisticImages : undefined,
        }),
      );
      scrollToBottom('smooth');

      try {
        const result = await invoke<{
          run_id: string;
          prompt_id?: string | null;
          images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
        }>('send_message', {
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
        });
        dispatch(
          runIdSet({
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
          }),
        );
      } catch (e) {
        console.error('Retry invoke error:', e);
        dispatch(sendFailed({ sessionId: activeSessionId, error: String(e) }));
      }
    },
    [dispatch, store, scrollToBottom],
  );

  return {
    handleSend,
    handleQueueMessage,
    handleSendQueuedNow,
    handleRetry,
    handleAbort,
    handleSteer,
    handleBtwQuery,
  };
}
