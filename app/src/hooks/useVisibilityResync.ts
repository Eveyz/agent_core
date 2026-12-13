import { useEffect } from 'react';
import { useStore } from 'react-redux';
import { RootState } from '../store';
import { useAppDispatch } from './useAppDispatch';
import { resyncRun } from '../features/chat/chatSlice';
import { liveStreamStore } from '../features/chat/liveStreamStore';
import { flushRunLiveStreamsToRedux } from './useAgentEventListener';

export function useVisibilityResync() {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  useEffect(() => {
    const handleFocusOrVisibility = () => {
      if (document.visibilityState === 'hidden') return;
      const state = store.getState();

      const sid = state.project.activeSessionId;
      const isProcessing = sid ? !!state.chat.processing[sid] : false;
      const runId = sid ? state.chat.runId[sid] : null;

      if (isProcessing && runId) {
        flushRunLiveStreamsToRedux(dispatch, runId);
        const reduxSeq = store.getState().chat.lastSeqByRun[runId] ?? 0;
        const liveSeq = liveStreamStore.getLastSeq(runId) ?? 0;
        const fromSeq = Math.max(reduxSeq, liveSeq);
        dispatch(resyncRun({ runId, fromSeq }));
      }
    };

    document.addEventListener('visibilitychange', handleFocusOrVisibility);
    window.addEventListener('focus', handleFocusOrVisibility);

    return () => {
      document.removeEventListener('visibilitychange', handleFocusOrVisibility);
      window.removeEventListener('focus', handleFocusOrVisibility);
    };
  }, [dispatch, store]);
}
