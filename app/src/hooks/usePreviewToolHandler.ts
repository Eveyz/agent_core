/**
 * Preview tool-ended handling has been folded into the single Redux
 * `agentEventsBatch` listener in `store.ts` so the frontend no longer opens a
 * second global Tauri `listen('agent-event')` subscription.
 */
export function usePreviewToolHandler(): void {
  // Handled centrally in store.ts listenerMiddleware.
}
