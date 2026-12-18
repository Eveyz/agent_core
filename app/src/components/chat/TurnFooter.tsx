import { useState, useMemo, useCallback, useEffect, useRef, memo } from 'react';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import { useTranslation } from 'react-i18next';
import type { ChatEntry, TurnBlock } from '../../features/chat/chatSlice';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useCopyFeedback } from '../../hooks/useCopyFeedback';
import { openRightSidebar } from '../../features/ui/uiSlice';
import { progressiveToolVerbKey } from './turnHelpers';
import { formatModelDisplay } from '../../utils/formatModel';
import { formatTokenSpeed } from '../../hooks/useTokenCount';
import { liveStreamStore } from '../../features/chat/liveStreamStore';
import type { WebSource } from './webSources';
import type { MapFeature } from './mapSources';

/** After this many ms with no new stream tokens, show a "waiting on model" hint. */
const MODEL_IDLE_MS = 4_000;
/** Rotate witty waiting lines every N ms while still idle. */
const WAITING_ROTATE_MS = 8_000;

const WAITING_KEYS = [
  'chat.footer.modelWaiting',
  'chat.footer.modelWaitingAlt',
  'chat.footer.modelWaitingQuiet',
] as const;

const TurnFooter = memo(function TurnFooter({
  entry,
  model,
  sessionId,
  sources = [],
  mapFeatures = [],
  showProcessingIndicator = true,
}: {
  entry: ChatEntry;
  model?: string;
  sessionId?: string | null;
  sources?: WebSource[];
  mapFeatures?: MapFeature[];
  showProcessingIndicator?: boolean;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const { copied, copy } = useCopyFeedback(1500);
  // PERF-7: Skip expensive text concatenation while streaming (no endTime).
  // The footer renders null during streaming anyway, so the computation is wasted.
  const isStreaming = !entry.endTime;
  const sourceIcons = useMemo(() => {
    const seen = new Set<string>();
    const icons: { url: string; faviconUrl: string }[] = [];
    for (const s of sources) {
      const key = s.siteName || s.url;
      if (seen.has(key) || !s.faviconUrl) continue;
      seen.add(key);
      icons.push({ url: s.url, faviconUrl: s.faviconUrl });
      if (icons.length >= 3) break;
    }
    return icons;
  }, [sources]);

  const openSourcesOverview = useCallback(() => {
    dispatch(openRightSidebar({ tab: 'overview', section: 'web' }));
  }, [dispatch]);

  const openMapsOverview = useCallback(() => {
    dispatch(openRightSidebar({ tab: 'overview', section: 'maps' }));
  }, [dispatch]);
  const rawOutput = useMemo(() => {
    if (isStreaming || !entry.blocks) return '';
    return entry.blocks
      .filter((b): b is Extract<TurnBlock, { type: 'assistant' }> => b.type === 'assistant')
      .map((b) => b.text)
      .join('\n');
  }, [entry.blocks, isStreaming]);

  const endTimeText = useMemo(() => {
    if (!entry.endTime) return null;
    const d = new Date(entry.endTime);
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }, [entry.endTime]);

  const handleCopy = () => {
    if (!rawOutput) return;
    void copy(rawOutput);
  };

  const isProcessing = !entry.endTime;

  // Track whether any thinking/assistant block is currently streaming (boolean —
  // avoids O(N) text-length string fingerprinting and 60fps effect churn).
  const hasStreamActivity = useMemo(() => {
    if (!isProcessing || !entry.blocks) return false;
    for (let i = entry.blocks.length - 1; i >= 0; i--) {
      const b = entry.blocks[i];
      if ((b.type === 'thinking' || b.type === 'assistant') && b.isStreaming) {
        return true;
      }
    }
    return false;
  }, [entry.blocks, isProcessing]);

  const lastActivityRef = useRef(Date.now());
  // Discrete waiting stage: -1 while active (<4s idle), or 0..WAITING_KEYS.length-1
  // rotating every 8s — avoids 1Hz re-renders during long model pauses.
  const [waitingStage, setWaitingStage] = useState(-1);

  useEffect(() => {
    if (!isProcessing) {
      setWaitingStage(-1);
      return;
    }
    if (hasStreamActivity) {
      lastActivityRef.current = Date.now();
    }
  }, [hasStreamActivity, isProcessing, entry.blocks]);

  useEffect(() => {
    if (!isProcessing || !hasStreamActivity) {
      setWaitingStage(-1);
      return;
    }
    const id = window.setInterval(() => {
      if (document.visibilityState === 'hidden') return;
      const liveTs = liveStreamStore.getLastActivityAt(sessionId) ?? 0;
      const latest = Math.max(lastActivityRef.current, liveTs);
      const nextIdle = Math.max(0, Date.now() - latest);
      const nextStage =
        nextIdle < MODEL_IDLE_MS
          ? -1
          : Math.floor((nextIdle - MODEL_IDLE_MS) / WAITING_ROTATE_MS) % WAITING_KEYS.length;
      setWaitingStage((prev) => (prev === nextStage ? prev : nextStage));
    }, 1000);
    return () => window.clearInterval(id);
  }, [isProcessing, hasStreamActivity, sessionId]);

  const statusText = useMemo(() => {
    if (!isProcessing || !entry.blocks) return t('chat.footer.working');

    let preparingNames: Set<string> | null = null;
    let hasPreparing = false;
    let hasActiveTool = false;
    for (let i = 0; i < entry.blocks.length; i++) {
      const b = entry.blocks[i];
      if (b.type !== 'tool') continue;
      if (b.phase === 'preparing') {
        hasPreparing = true;
        if (b.name && b.name !== 'tool') {
          (preparingNames ??= new Set()).add(b.name);
        }
      } else if (b.active) {
        hasActiveTool = true;
      }
    }
    if (hasPreparing) {
      if (preparingNames && preparingNames.size === 1) {
        const onlyName = preparingNames.values().next().value as string;
        const verb = t(`chat.tools.verbs.${progressiveToolVerbKey(onlyName)}`);
        // "Editing…" / "Writing…" — same progressive tense as the tool row.
        // Avoid "Generating write_file" which sounds like codegen.
        return t('chat.footer.callingTool', { verb });
      }
      return t('chat.footer.callingTools');
    }

    if (hasActiveTool) {
      return t('chat.footer.working');
    }

    // Model still streaming (or mid-stream silence before tool_call).
    if (hasStreamActivity) {
      if (waitingStage >= 0) {
        return t(WAITING_KEYS[waitingStage]);
      }
      return t('chat.footer.modelThinking');
    }

    return t('chat.footer.working');
  }, [entry.blocks, isProcessing, hasStreamActivity, waitingStage, t]);

  const modelDisplay = useMemo(
    () => formatModelDisplay(model),
    [model],
  );

  const speedDisplay = useMemo(() => {
    if (isProcessing || !entry.tokensPerSec || entry.tokensPerSec <= 0) return null;
    const text = t('chat.stats.speed', {
      speed: formatTokenSpeed(entry.tokensPerSec),
      defaultValue: `${formatTokenSpeed(entry.tokensPerSec)} tok/s`,
    });
    const tooltip =
      entry.outputTokens && entry.generationMs
        ? t('chat.stats.speedDetailsTooltip', {
            tokens: entry.outputTokens,
            secs: (entry.generationMs / 1000).toFixed(1),
            defaultValue: `${entry.outputTokens} output tokens in ${(entry.generationMs / 1000).toFixed(1)}s`,
          })
        : undefined;
    return { text, tooltip };
  }, [entry.generationMs, entry.outputTokens, entry.tokensPerSec, isProcessing, t]);

  if (isProcessing) {
    if (!showProcessingIndicator) return null;
    return (
      <div className="turn-footer turn-footer-processing">
        <div className="black-hole-spinner" style={{ width: 12, height: 12 }} />
        <span className="turn-end-time">{statusText}</span>
      </div>
    );
  }

  if (!endTimeText && !rawOutput && !modelDisplay && sources.length === 0 && mapFeatures.length === 0) {
    return null;
  }

  const hasSources = sources.length > 0;
  const hasMaps = mapFeatures.length > 0;

  return (
    <div
      className={`turn-footer${hasSources || hasMaps ? ' turn-footer-has-sources' : ''}`}
    >
      {rawOutput && !isProcessing && (
        <button
          type="button"
          className="turn-copy-btn"
          onClick={handleCopy}
          title={copied ? 'Copied' : 'Copy response'}
          aria-label={copied ? 'Copied' : 'Copy response'}
        >
          {copied ? <CheckIcon size={12} color="var(--success)" /> : <CopyIcon size={12} />}
        </button>
      )}
      {modelDisplay && (
        <span className="turn-model-label" title={modelDisplay.tooltip}>
          {modelDisplay.label}
        </span>
      )}
      {speedDisplay && (
        <span className="turn-speed-label" title={speedDisplay.tooltip}>
          {speedDisplay.text}
        </span>
      )}
      {hasSources && (
        <button
          type="button"
          className="turn-sources-chip"
          onClick={openSourcesOverview}
          title={t('chat.turn.sourcesTitle', { count: sources.length })}
        >
          <span className="turn-sources-favicons" aria-hidden>
            {sourceIcons.map((icon) => (
              <img
                key={icon.url}
                className="turn-sources-favicon"
                src={icon.faviconUrl}
                alt=""
                loading="lazy"
                referrerPolicy="no-referrer"
              />
            ))}
          </span>
          <span>{t('chat.turn.sources')}</span>
        </button>
      )}
      {hasMaps && (
        <button
          type="button"
          className="turn-sources-chip"
          onClick={openMapsOverview}
          title={t('chat.turn.mapsTitle', { count: mapFeatures.length })}
        >
          <span>{t('chat.turn.maps')}</span>
        </button>
      )}
      {endTimeText && <span className="turn-end-time">{endTimeText}</span>}
    </div>
  );
});

export default TurnFooter;
