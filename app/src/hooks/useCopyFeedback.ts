import { useCallback, useEffect, useRef, useState } from 'react';

/**
 * Shared clipboard-copy feedback hook (`copied` auto-resets after `durationMs`,
 * resets its timer on repeated clicks, and cleans up on unmount).
 */
export function useCopyFeedback(durationMs = 1500) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, []);

  const copy = useCallback(
    async (text: string): Promise<boolean> => {
      try {
        await navigator.clipboard.writeText(text);
        if (!mountedRef.current) return true;
        setCopied(true);
        if (timerRef.current !== null) {
          clearTimeout(timerRef.current);
        }
        timerRef.current = setTimeout(() => {
          timerRef.current = null;
          if (mountedRef.current) setCopied(false);
        }, durationMs);
        return true;
      } catch {
        return false;
      }
    },
    [durationMs],
  );

  return { copied, copy };
}
