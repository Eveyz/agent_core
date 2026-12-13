// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  cacheHitRate: null as number | null,
  tokenSpeed: {
    tokensPerSec: null as number | null,
    isLive: false,
    outputTokens: undefined as number | undefined,
    generationMs: undefined as number | undefined,
  },
}));

vi.mock('../../hooks/useTokenCount', () => ({
  useTurnCount: () => 2,
  useCacheHitRate: () => mocks.cacheHitRate,
  useTokenSpeed: () => mocks.tokenSpeed,
  formatTokenSpeed: (tps: number) => (tps >= 100 ? String(Math.round(tps)) : tps.toFixed(1)),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, values?: { count?: number; pct?: string | number; speed?: string | number }) => {
      if (key === 'chat.stats.turns') return `${values?.count} turns`;
      if (key === 'chat.stats.cacheHit') return `Cache hit: ${values?.pct}`;
      if (key === 'chat.stats.speed') return `${values?.speed} tok/s`;
      return key;
    },
  }),
}));

import { ChatStats } from './ChatInput';

describe('ChatStats cache hit & token speed', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    mocks.cacheHitRate = null;
    mocks.tokenSpeed = { tokensPerSec: null, isLive: false, outputTokens: undefined, generationMs: undefined };
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('keeps placeholders visible before the latest turn reports usage or speed', () => {
    act(() => root.render(<ChatStats />));

    expect(container.textContent).toContain('Cache hit: --');
    expect(container.textContent).toContain('-- tok/s');
  });

  it('renders the reported hit rate and generation speed', () => {
    mocks.cacheHitRate = 0.421;
    mocks.tokenSpeed = { tokensPerSec: 54.6, isLive: false, outputTokens: 120, generationMs: 2200 };
    act(() => root.render(<ChatStats />));

    expect(container.textContent).toContain('Cache hit: 42%');
    expect(container.textContent).toContain('54.6 tok/s');
  });

  it('marks live streaming speed with is-live class', () => {
    mocks.tokenSpeed = { tokensPerSec: 128.4, isLive: true, outputTokens: undefined, generationMs: undefined };
    act(() => root.render(<ChatStats />));

    const speedEl = container.querySelector('.chat-stat-speed');
    expect(speedEl?.textContent).toBe('128 tok/s');
    expect(speedEl?.classList.contains('is-live')).toBe(true);
  });
});
