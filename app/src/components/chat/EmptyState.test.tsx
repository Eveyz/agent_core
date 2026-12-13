// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import settingsReducer, { type AppConfig } from '../../features/settings/settingsSlice';
import projectReducer from '../../features/project/projectSlice';
import { EmptyState } from './EmptyState';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async () => []),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(async () => null),
}));

vi.mock('../../hooks/useGitBranch', () => ({
  useGitBranch: () => ({ activeBranch: 'main', isGitRepo: true }),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (_key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? _key,
  }),
}));

function makeConfig(apiKey: string): AppConfig {
  return {
    default_model: 'openai/gpt-4o',
    providers: {
      openai: {
        name: 'OpenAI',
        base_url: 'https://api.openai.com/v1',
        api_key: apiKey,
        max_context_tokens: 128_000,
        react_enabled: true,
        max_iterations: 100,
        request_timeout_secs: 1800,
        models: { 'gpt-4o': { model_id: 'gpt-4o', thinking_enabled: false } },
      },
    },
    permissions: { mode: 'standard', rules: [], whitelist: [], blacklist: [] },
    mcp: { servers: [] },
  };
}

function makeStore(apiKey: string, activeProjectId = '__adhoc_chat__') {
  return configureStore({
    reducer: { settings: settingsReducer, project: projectReducer },
    preloadedState: {
      settings: {
        isOpen: false,
        activeTab: 'general' as const,
        config: makeConfig(apiKey),
        providerPresets: [],
        modelCapabilities: {},
        loading: false,
        saving: false,
        error: null,
        appearance: 'system' as const,
        themePreset: 'warm-paper' as const,
        fontPreset: 'editorial-serif' as const,
        fontSize: 'default' as const,
        agentTrace: 'concise' as const,
      },
      project: {
        projects: [
          {
            id: '__adhoc_chat__',
            name: 'Default',
            path: '/tmp/sessions',
            created_at: '',
            updated_at: '',
            pinned: false,
          },
          {
            id: 'proj-1',
            name: 'my-web-app',
            path: '/Users/dev/my-web-app',
            created_at: '',
            updated_at: '',
            pinned: false,
          },
        ],
        activeProjectId,
        sessions: {},
        activeSessionId: null,
        loading: false,
        error: null,
      },
    },
  });
}

describe('EmptyState (minimal editorial home)', () => {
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

  it('renders clean editorial greeting and general chat chips with zero solar-system clutter', () => {
    const onSend = vi.fn();
    const store = makeStore('sk-valid');
    act(() => {
      root.render(
        <Provider store={store}>
          <EmptyState onSend={onSend} />
        </Provider>,
      );
    });

    expect(container.querySelector('.solar-system')).toBeNull();
    expect(container.querySelector('.star-field')).toBeNull();
    expect(container.textContent).toContain('General Chat');
    expect(container.textContent).not.toContain('thiserror');

    const chips = container.querySelectorAll<HTMLButtonElement>('.empty-chip');
    expect(chips.length).toBe(4);
    act(() => {
      chips[0]?.click();
    });
    expect(onSend).toHaveBeenCalledTimes(1);
  });

  it('adapts eyebrow pill and chips when a real workspace project is active', () => {
    const store = makeStore('sk-valid', 'proj-1');
    act(() => {
      root.render(
        <Provider store={store}>
          <EmptyState onSend={vi.fn()} />
        </Provider>,
      );
    });

    expect(container.textContent).toContain('my-web-app');
    expect(container.textContent).toContain('main');
    expect(container.textContent).toContain('Explore codebase');
    expect(container.textContent).toContain('Review git diff');
  });

  it('shows the connect-provider guardrail card when no usable API key is configured', () => {
    const store = makeStore('');
    act(() => {
      root.render(
        <Provider store={store}>
          <EmptyState onSend={vi.fn()} />
        </Provider>,
      );
    });

    expect(container.querySelector('.empty-setup-card')).not.toBeNull();
    expect(container.querySelectorAll('.empty-chip').length).toBe(0);

    const setupBtn = container.querySelector<HTMLButtonElement>('.empty-setup-btn-primary');
    act(() => {
      setupBtn?.click();
    });
    expect(store.getState().settings.onboardingReplaying).toBe(true);
  });
});
