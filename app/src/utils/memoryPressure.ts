/**
 * Central background memory-trim registry.
 *
 * When the desktop window is hidden/minimized for more than 60 seconds,
 * registered caches (Markdown HTML, Shiki highlighting, conversation views,
 * attachment previews) shrink to 25% of their byte budgets to keep idle RAM
 * minimal without impacting active foreground performance.
 */

type TrimCallback = (ratio: number) => void;

const IDLE_TRIM_DELAY_MS = 60_000;
const IDLE_TRIM_RATIO = 0.25;

const trimmers = new Set<TrimCallback>();
let installed = false;
let idleTimer: ReturnType<typeof setTimeout> | null = null;

function installVisibilityWatcher(): void {
  if (installed || typeof document === 'undefined') return;
  installed = true;

  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      if (idleTimer !== null) clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        idleTimer = null;
        if (document.visibilityState === 'hidden') {
          trimRegisteredCaches(IDLE_TRIM_RATIO);
        }
      }, IDLE_TRIM_DELAY_MS);
    } else if (idleTimer !== null) {
      clearTimeout(idleTimer);
      idleTimer = null;
    }
  });
}

export function registerMemoryTrimmer(callback: TrimCallback): () => void {
  installVisibilityWatcher();
  trimmers.add(callback);
  return () => {
    trimmers.delete(callback);
  };
}

export function trimRegisteredCaches(ratio = IDLE_TRIM_RATIO): void {
  for (const trim of trimmers) {
    try {
      trim(ratio);
    } catch {
      // ignore individual cache trim failure
    }
  }
}
