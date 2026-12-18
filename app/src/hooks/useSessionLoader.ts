import { useEffect, useRef } from 'react';
import { useStore } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import type { RootState } from '../store';
import { useAppDispatch } from './useAppDispatch';
import {
  resumeSession,
  setActiveSession,
} from '../features/project/projectSlice';
import { plansHydrated } from '../features/chat/chatSlice';
import type { ParkedPlan, PlanDetail, TodoItem } from '../features/chat/types';

interface UseSessionLoaderProps {
  projectsLoaded: boolean;
  activeProjectId: string | null;
  activeSessionId: string | null;
  scrollToBottom: (behavior?: ScrollBehavior) => void;
}

export function useSessionLoader({
  projectsLoaded,
  activeProjectId,
  activeSessionId,
  scrollToBottom,
}: UseSessionLoaderProps) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const requestSeqRef = useRef(0);
  const inFlightResumesRef = useRef(new Map<string, Promise<unknown>>());

  useEffect(() => {
    if (!projectsLoaded || !activeProjectId) return;
    if (!activeSessionId) return;

    const requestSeq = ++requestSeqRef.current;
    const requestedSessionId = activeSessionId;
    let scrollTimer: ReturnType<typeof setTimeout> | undefined;

    const chatState = store.getState().chat;
    const alreadyHydrated =
      Boolean(chatState._resumedFromBackend[requestedSessionId]) ||
      (chatState.entries[requestedSessionId]?.length ?? 0) > 0;

    const loadPlansAndScroll = async () => {
      try {
        const dto = await invoke<{
          items: TodoItem[];
          parked: ParkedPlan[];
          plans?: PlanDetail[];
          active_plan_id?: string | null;
          active_plan_title?: string | null;
        }>('get_session_plans', { sessionId: requestedSessionId });
        if (requestSeq !== requestSeqRef.current) return;
        dispatch(
          plansHydrated({
            sessionId: requestedSessionId,
            items: dto.items ?? [],
            parked: dto.parked ?? [],
            plans: dto.plans ?? [],
            activePlanId: dto.active_plan_id ?? null,
            activePlanTitle: dto.active_plan_title ?? null,
          }),
        );
      } catch (e) {
        console.warn('get_session_plans failed', e);
      }
      if (requestSeq === requestSeqRef.current) {
        scrollTimer = setTimeout(() => scrollToBottom('auto'), 100);
      }
    };

    if (alreadyHydrated) {
      // Session entries are already cached in Redux (or already confirmed empty) —
      // skip redundant `resume_session` IPC transfer and only refresh plans.
      void loadPlansAndScroll();
    } else {
      let pending = inFlightResumesRef.current.get(requestedSessionId);
      if (!pending) {
        pending = dispatch(resumeSession(requestedSessionId)).finally(() => {
          inFlightResumesRef.current.delete(requestedSessionId);
        });
        inFlightResumesRef.current.set(requestedSessionId, pending);
      }
      void pending.then(async (result) => {
        if (requestSeq !== requestSeqRef.current) return;
        if (!resumeSession.fulfilled.match(result)) {
          dispatch(setActiveSession(null));
          return;
        }
        await loadPlansAndScroll();
      });
    }

    return () => {
      requestSeqRef.current += 1;
      if (scrollTimer !== undefined) clearTimeout(scrollTimer);
    };
  }, [projectsLoaded, dispatch, store, activeProjectId, activeSessionId, scrollToBottom]);
}
