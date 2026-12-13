// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key,
  }),
}));

import settingsReducer, { type AppConfig } from '../../features/settings/settingsSlice';
import { ThinkingLevelSelector } from './ThinkingLevelSelector';

function makeStore(config: AppConfig) {
  return configureStore({
    reducer: {
      settings: settingsReducer,
    },
    preloadedState: {
      settings: {
        isOpen: false,
        activeTab: 'general' as const,
        config,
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
    },
  });
}

const BASE_CONFIG: AppConfig = {
  default_model: 'nividia/nemotron-3.5-lightning-30b-a3b',
  providers: {
    nividia: {
      name: 'nividia',
      base_url: 'https://integrate.api.nvidia.com/v1',
      api_key: 'sk-test',
      max_context_tokens: 128000,
      react_enabled: true,
      max_iterations: 100,
      request_timeout_secs: 1800,
      models: {
        'nemotron-3.5-lightning-30b-a3b': {
          model_id: 'nvidia/nemotron-3.5-lightning-30b-a3b',
          max_context_tokens: 1000000,
          thinking_enabled: false,
        },
      },
    },
    openai: {
      name: 'OpenAI',
      base_url: 'https://api.openai.com/v1',
      api_key: 'sk-test',
      max_context_tokens: 128000,
      react_enabled: true,
      max_iterations: 100,
      request_timeout_secs: 1800,
      models: {
        'gpt-4o-mini': {
          model_id: 'gpt-4o-mini',
          thinking_enabled: false,
        },
      },
    },
    custom: {
      name: 'Custom',
      base_url: 'https://my.local/v1',
      api_key: 'sk-local',
      max_context_tokens: 128000,
      react_enabled: true,
      max_iterations: 100,
      request_timeout_secs: 1800,
      models: {
        'my-private-model': {
          model_id: 'org/my-private-model',
          thinking_enabled: false,
        },
      },
    },
  },
  permissions: {
    mode: 'standard',
    rules: [],
    whitelist: [],
    blacklist: [],
  },
  mcp: { servers: [] },
};

describe('ThinkingLevelSelector', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    invokeMock.mockReset();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('renders for thinking models and dispatches patch_model_settings for High and Off', async () => {
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'patch_model_settings') {
        const patch = args.patch as { thinking_enabled?: boolean; reasoning_effort?: string | null };
        return {
          ...BASE_CONFIG,
          providers: {
            ...BASE_CONFIG.providers,
            nividia: {
              ...BASE_CONFIG.providers.nividia,
              models: {
                'nemotron-3.5-lightning-30b-a3b': {
                  ...BASE_CONFIG.providers.nividia.models['nemotron-3.5-lightning-30b-a3b'],
                  thinking_enabled: patch.thinking_enabled ?? false,
                  reasoning_effort: patch.reasoning_effort ?? undefined,
                },
              },
            },
          },
        };
      }
      if (cmd === 'resolve_all_model_capabilities') return {};
      return undefined;
    });

    const store = makeStore(BASE_CONFIG);
    act(() =>
      root.render(
        <Provider store={store}>
          <ThinkingLevelSelector currentModel="nividia/nemotron-3.5-lightning-30b-a3b" />
        </Provider>,
      ),
    );

    const trigger = container.querySelector<HTMLButtonElement>('.thinking-selector-trigger');
    expect(trigger).not.toBeNull();
    expect(trigger?.textContent).toContain('Off');

    // Open menu and pick High
    act(() => {
      trigger?.click();
    });
    const items = Array.from(
      container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
    );
    const highItem = items.find((b) => b.textContent?.includes('High'));
    expect(highItem).toBeDefined();

    await act(async () => {
      highItem?.click();
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'patch_model_settings',
      expect.objectContaining({
        modelKey: 'nividia/nemotron-3.5-lightning-30b-a3b',
        patch: { thinking_enabled: true, reasoning_effort: 'high' },
      }),
    );
    expect(trigger?.textContent).toContain('High');

    // Reopen and switch back to Off — must clear reasoning_effort to null
    act(() => {
      trigger?.click();
    });
    const offItem = Array.from(
      container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
    ).find((b) => b.textContent?.includes('Off'));
    expect(offItem).toBeDefined();

    await act(async () => {
      offItem?.click();
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'patch_model_settings',
      expect.objectContaining({
        modelKey: 'nividia/nemotron-3.5-lightning-30b-a3b',
        patch: { thinking_enabled: false, reasoning_effort: null },
      }),
    );
    expect(trigger?.textContent).toContain('Off');
  });

  it('still renders adjustable thinking controls for unknown custom models', () => {
    const store = makeStore(BASE_CONFIG);
    act(() =>
      root.render(
        <Provider store={store}>
          <ThinkingLevelSelector currentModel="custom/my-private-model" />
        </Provider>,
      ),
    );
    const trigger = container.querySelector<HTMLButtonElement>('.thinking-selector-trigger');
    expect(trigger).not.toBeNull();
  });

  it('hides itself for known non-thinking models like gpt-4o-mini', () => {
    const store = makeStore(BASE_CONFIG);
    act(() =>
      root.render(
        <Provider store={store}>
          <ThinkingLevelSelector currentModel="openai/gpt-4o-mini" />
        </Provider>,
      ),
    );
    expect(container.querySelector('.thinking-selector-trigger')).toBeNull();
  });
});
