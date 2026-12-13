const REMOTE_RETRY_RE =
  /Failed to connect to remote model \(([^)]+)\), retrying in (\d+(?:\.\d+)?)s \(attempt (\d+)\/(\d+)\)/i;

/** Codes that all mean "can't reach the model right now — retrying". */
export const CONNECTION_RETRY_CODES = new Set([
  'model_retry',
  'model_stream_retry',
]);

export function isRemoteConnectionRetry(text: string, code?: string): boolean {
  if (code && CONNECTION_RETRY_CODES.has(code)) return true;
  return REMOTE_RETRY_RE.test(text) || /Failed to connect to remote model/i.test(text);
}

/** Pick i18n keys for a compaction strategy (with / without token counts). */
export function compactStrategyI18nKeys(strategy?: string): {
  withCounts: string;
  generic: string;
} {
  const normalized = (strategy ?? '').split('+')[0];
  switch (normalized) {
    case 'chunked_drop':
    case 'trim_to_fit':
      return {
        withCounts: 'chat.recovery.compactedDrop',
        generic: 'chat.recovery.compactedDropGeneric',
      };
    case 'llm_summary':
      return {
        withCounts: 'chat.recovery.compactedSummary',
        generic: 'chat.recovery.compactedSummaryGeneric',
      };
    case 'micro_compact':
      return {
        withCounts: 'chat.recovery.compactedMicro',
        generic: 'chat.recovery.compactedMicroGeneric',
      };
    default:
      return {
        withCounts: 'chat.recovery.compacted',
        generic: 'chat.recovery.compactedGeneric',
      };
  }
}

/**
 * Map runtime notice text/code → locale key. Prefer `code` so display does not
 * depend on the backend's English phrasing.
 */
export function translateRecoveryMessage(
  text: string,
  t: (key: string, opts?: Record<string, unknown>) => string,
  code?: string,
  details?: { tokens_before?: number; tokens_after?: number; strategy?: string },
): string {
  if (code === 'context_compacted') {
    const legacyCounts = text.match(/(\d+)\s*→\s*(\d+)\s*tokens/i);
    const before = details?.tokens_before ?? (legacyCounts ? Number(legacyCounts[1]) : undefined);
    const after = details?.tokens_after ?? (legacyCounts ? Number(legacyCounts[2]) : undefined);
    const keys = compactStrategyI18nKeys(details?.strategy);
    if (before !== undefined && after !== undefined) {
      return t(keys.withCounts, {
        before: before.toLocaleString('en-US'),
        after: after.toLocaleString('en-US'),
      });
    }
    return t(keys.generic);
  }

  // Connection / transient retries: show the specific real reason, attempt, and delay.
  if (isRemoteConnectionRetry(text, code)) {
    const detail = text.match(REMOTE_RETRY_RE);
    if (detail) {
      const reasonRaw = detail[1].trim().toLowerCase();
      const params = {
        seconds: detail[2],
        attempt: detail[3],
        total: detail[4],
      };
      if (reasonRaw.includes('rate limit') || reasonRaw.includes('429')) {
        return t('chat.recovery.rateLimitRetry', params);
      }
      const serverStatusMatch = reasonRaw.match(/server error\s*(\d{3})/);
      if (serverStatusMatch) {
        return t('chat.recovery.serverErrorStatusRetry', {
          ...params,
          status: serverStatusMatch[1],
        });
      }
      if (reasonRaw.includes('server error')) {
        return t('chat.recovery.serverErrorRetry', params);
      }
      if (reasonRaw.includes('timeout')) {
        return t('chat.recovery.timeoutRetry', params);
      }
      if (reasonRaw.includes('stream interrupted')) {
        return t('chat.recovery.streamInterruptedRetry', params);
      }
      if (reasonRaw.includes('empty response')) {
        return t('chat.recovery.emptyResponseRetry', params);
      }
      return t('chat.recovery.unreachableRetry', params);
    }
    return t('chat.recovery.unreachable');
  }

  if (code === 'context_compaction_retry') {
    const compactMatch = text.match(/compacting to\s*(\d+)%/i);
    if (compactMatch) {
      return t('chat.recovery.compacting', { percentage: compactMatch[1] });
    }
    return t('chat.recovery.compactingGeneric');
  }

  if (code === 'max_tokens_escalation') {
    const escalateMatch = text.match(/escalating max_tokens to\s*(\d+)/i);
    if (escalateMatch) {
      return t('chat.recovery.escalating', { maxTokens: escalateMatch[1] });
    }
    return t('chat.recovery.escalatingGeneric');
  }

  if (code === 'fallback_model') {
    const switchMatch = text.match(/switching to fallback model:\s*(.*)/i);
    if (switchMatch) {
      return t('chat.recovery.switchingModel', { model: switchMatch[1].trim() });
    }
    return t('chat.recovery.switchingModelGeneric');
  }

  // Legacy / uncoded English messages (older persisted turns).
  const compactMatch = text.match(/context too long;\s*compacting to\s*(\d+)%\s*before retry/i);
  if (compactMatch) {
    return t('chat.recovery.compacting', { percentage: compactMatch[1] });
  }

  const escalateMatch = text.match(/escalating max_tokens to\s*(\d+)/i);
  if (escalateMatch) {
    return t('chat.recovery.escalating', { maxTokens: escalateMatch[1] });
  }

  const delayMatch = text.match(/retrying model call after\s*(\d+)ms/i);
  if (delayMatch) {
    return t('chat.recovery.retryingDelay', { delay: delayMatch[1] });
  }

  const switchMatch = text.match(/switching to fallback model:\s*(.*)/i);
  if (switchMatch) {
    return t('chat.recovery.switchingModel', { model: switchMatch[1].trim() });
  }

  const retryingInMatch = text.match(/retrying in\s*(.*)/i);
  if (retryingInMatch) {
    return t('chat.recovery.retryingIn', { time: retryingInMatch[1] });
  }

  if (text.toLowerCase().includes('retrying model call')) {
    return t('chat.recovery.retrying');
  }

  // Never leak raw English backend copy into a non-English UI when we can
  // tell this is a recovery banner.
  if (code || /retry|compact|fallback|escalat/i.test(text)) {
    return t('chat.recovery.retrying');
  }

  return text;
}

export function isActiveRecoveryNotice(text: string, code?: string): boolean {
  return (
    isRemoteConnectionRetry(text, code) ||
    code === 'context_compaction_retry' ||
    code === 'max_tokens_escalation' ||
    code === 'fallback_model' ||
    /retrying|compacting|escalating|switching to fallback/i.test(text)
  );
}
