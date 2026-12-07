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
