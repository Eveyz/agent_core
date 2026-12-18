import { useState, useEffect, useRef, useCallback } from 'react';

/** In-memory drafts keyed by session id (LRU-capped). Survives ChatInput unmount. */
const MAX_DRAFTS = 100;
const sessionDrafts = new Map<string, string>();

export function getSessionDraft(sessionId: string): string {
  const val = sessionDrafts.get(sessionId);
  if (val === undefined) return '';
  // Refresh LRU recency.
  sessionDrafts.delete(sessionId);
  sessionDrafts.set(sessionId, val);
  return val;
}

export function setSessionDraft(sessionId: string, text: string): void {
  if (text) {
    sessionDrafts.delete(sessionId);
    sessionDrafts.set(sessionId, text);
    while (sessionDrafts.size > MAX_DRAFTS) {
      const oldest = sessionDrafts.keys().next().value;
      if (oldest === undefined) break;
      sessionDrafts.delete(oldest);
    }
  } else {
    sessionDrafts.delete(sessionId);
  }
}

export function clearSessionDraft(sessionId: string): void {
  sessionDrafts.delete(sessionId);
}

/** Test helper — clears the module cache between tests. */
export function _resetSessionDraftsForTests() {
  sessionDrafts.clear();
}

/**
 * Per-session composer draft. Switching sessions saves the current text and
 * restores the target session's draft (or empty). A brief null session id
 * (new-session creation) keeps the textarea contents until a real id arrives.
 */
export function useSessionDraft(sessionId: string | null) {
  const [input, setInputState] = useState(() =>
    sessionId ? getSessionDraft(sessionId) : '',
  );
  const sessionIdRef = useRef(sessionId);
  const inputRef = useRef(input);
  inputRef.current = input;

  useEffect(() => {
    const prev = sessionIdRef.current;
    const next = sessionId;
    if (prev === next) return;

    if (prev) {
      setSessionDraft(prev, inputRef.current);
    }

    sessionIdRef.current = next;

    // Brief null while creating a session — leave the textarea alone.
    if (!next) return;

    setInputState(getSessionDraft(next));
  }, [sessionId]);

  const setInput = useCallback((value: string | ((prev: string) => string)) => {
    const next = typeof value === 'function' ? value(inputRef.current) : value;
    inputRef.current = next;
    const sid = sessionIdRef.current;
    if (sid) setSessionDraft(sid, next);
    setInputState(next);
  }, []);

  const clearDraft = useCallback(() => {
    inputRef.current = '';
    const sid = sessionIdRef.current;
    if (sid) clearSessionDraft(sid);
    setInputState('');
  }, []);

  return { input, setInput, clearDraft };
}
