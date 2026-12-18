import { useEffect } from 'react';
import { useStore } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import type { RootState } from '../store';
import { useAppDispatch } from './useAppDispatch';
import { agentAborted } from '../features/chat/chatSlice';
import { flushSessionLiveStreamsToRedux } from './useAgentEventListener';

interface UseKeyboardShortcutsProps {
  isProcessing: boolean;
  sessionId: string | null;
}

function hasOpenModalOrMenu(): boolean {
  if (typeof document === 'undefined') return false;
  return Boolean(
    document.querySelector(
      'dialog[open], [role="dialog"][aria-modal="true"], .dialog-overlay, .settings-modal-backdrop, [role="menu"], [role="listbox"]',
    ),
  );
}

export function useKeyboardShortcuts({ isProcessing, sessionId }: UseKeyboardShortcutsProps) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  useEffect(() => {
    if (!isProcessing || !sessionId) return;
    const handler = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (hasOpenModalOrMenu()) return;
      e.preventDefault();
      const runId = store.getState().chat.runId[sessionId] ?? null;
      flushSessionLiveStreamsToRedux(dispatch, sessionId);
      dispatch(agentAborted({ sessionId }));
      invoke('abort_agent', { runId, sessionId }).catch((err) =>
        console.error('Failed to abort agent:', err),
      );
    };
    document.addEventListener('keydown', handler);
    return () => document.removeEventListener('keydown', handler);
  }, [isProcessing, dispatch, store, sessionId]);
}
