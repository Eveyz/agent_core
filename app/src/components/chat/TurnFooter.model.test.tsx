// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { UserRow } from './UserRow';
import TurnFooter from './TurnFooter';
import uiReducer from '../../features/ui/uiSlice';
import type { ChatEntry } from '../../features/chat/types';

function makeStore() {
  return configureStore({ reducer: { ui: uiReducer } });
}

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

describe('Model attribution placement', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('does not render any model name under a user message', () => {
    const userEntry: ChatEntry = {
      id: 'user-1',
      type: 'user',
      text: 'Hello there',
      model: 'nividia/nvidia/nemotron-3-ultra-550b-a55b',
    };
    const store = makeStore();
    act(() => {
      root.render(
        <Provider store={store}>
          <UserRow entry={userEntry} />
        </Provider>,
      );
    });
    expect(container.textContent).toContain('Hello there');
    expect(container.textContent).not.toContain('nemotron');
    expect(container.textContent).not.toContain('nividia');
    // Historical user messages without a fresh createdAt must not replay entry animation.
    expect(container.querySelector('.message-enter')).toBeNull();
  });

  it('applies message-enter animation class only to freshly sent user messages', () => {
    const freshUserEntry: ChatEntry = {
      id: 'user-fresh',
      type: 'user',
      text: 'Just sent!',
      createdAt: Date.now(),
    };
    const store = makeStore();
    act(() => {
      root.render(
        <Provider store={store}>
          <UserRow entry={freshUserEntry} />
        </Provider>,
      );
    });
    expect(container.querySelector('.user-row.message-enter')).not.toBeNull();
  });

  it('renders deduplicated model name next to the copy button in TurnFooter', () => {
    const turnEntry: ChatEntry = {
      id: 'turn-1',
      type: 'turn',
      model: 'nividia/nvidia/nemotron-3-ultra-550b-a55b',
      startTime: 1000,
      endTime: 2000,
      blocks: [{ type: 'assistant', text: 'Answer text', isStreaming: false }],
    };
    const store = makeStore();
    act(() => {
      root.render(
        <Provider store={store}>
          <TurnFooter entry={turnEntry} model={turnEntry.model} />
        </Provider>,
      );
    });

    const copyBtn = container.querySelector('.turn-copy-btn');
    const modelLabel = container.querySelector('.turn-model-label');
    expect(copyBtn).not.toBeNull();
    expect(modelLabel).not.toBeNull();
    expect(modelLabel?.textContent).toBe('nemotron-3-ultra-550b-a55b');
    expect(modelLabel?.getAttribute('title')).toBe('nvidia/nemotron-3-ultra-550b-a55b (nividia)');
    // Model label sits immediately after the copy button.
    expect(copyBtn?.nextElementSibling).toBe(modelLabel);
  });

  it('transitions cleanly from streaming to completed without violating Rules of Hooks', () => {
    const streamingEntry: ChatEntry = {
      id: 'turn-2',
      type: 'turn',
      model: 'nividia/nvidia/nemotron-3-ultra-550b-a55b',
      startTime: 1000,
      blocks: [{ type: 'assistant', text: 'Streaming…', isStreaming: true }],
    };
    const store = makeStore();
    act(() => {
      root.render(
        <Provider store={store}>
          <TurnFooter entry={streamingEntry} model={streamingEntry.model} />
        </Provider>,
      );
    });
    expect(container.querySelector('.turn-footer-processing')).not.toBeNull();

    const completedEntry: ChatEntry = {
      ...streamingEntry,
      endTime: 2500,
      blocks: [{ type: 'assistant', text: 'Done!', isStreaming: false }],
    };
    act(() => {
      root.render(
        <Provider store={store}>
          <TurnFooter entry={completedEntry} model={completedEntry.model} />
        </Provider>,
      );
    });
    expect(container.querySelector('.turn-model-label')?.textContent).toBe('nemotron-3-ultra-550b-a55b');
  });

  it('renders generation speed metric when tokensPerSec is present on a completed turn', () => {
    const turnEntry: ChatEntry = {
      id: 'turn-3',
      type: 'turn',
      model: 'openai/gpt-4o',
      startTime: 1000,
      endTime: 3000,
      tokensPerSec: 68.4,
      outputTokens: 137,
      generationMs: 2000,
      blocks: [{ type: 'assistant', text: 'Answer text', isStreaming: false }],
    };
    const store = makeStore();
    act(() => {
      root.render(
        <Provider store={store}>
          <TurnFooter entry={turnEntry} model={turnEntry.model} />
        </Provider>,
      );
    });

    const speedLabel = container.querySelector('.turn-speed-label');
    expect(speedLabel).not.toBeNull();
  });
});
