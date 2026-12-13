// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import settingsReducer, { type AppConfig } from '../../features/settings/settingsSlice';
import { ModelSelector } from './ModelSelector';

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (_key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? _key,
  }),
}));

function makeConfig(): AppConfig {
  return {
    default_model: 'nividia/nvidia/nemotron-3.5-lightning-30b-a3b',
    providers: {
      nividia: {
        name: 'nividia',
        base_url: 'https://integrate.api.nvidia.com/v1',
        api_key: 'sk-test',
        max_context_tokens: 1_000_000,
        react_enabled: true,
        max_iterations: 100,
        request_timeout_secs: 1800,
        models: {
          'nvidia/nemotron-3.5-lightning-30b-a3b': {
            model_id: 'nvidia/nemotron-3.5-lightning-30b-a3b',
            max_context_tokens: 1_000_000,
            thinking_enabled: true,
            reasoning_effort: 'high',
            supports_thinking: true,
            effort_levels: ['low', 'medium', 'high', 'xhigh'],
          },
        },
      },
      openai: {
        name: 'OpenAI',
        base_url: 'https://api.openai.com/v1',
        api_key: 'sk-test',
        max_context_tokens: 128_000,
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
    },
    permissions: {
      mode: 'standard',
      auto_allow_up_to: 'readonly',
      rules: [],
      whitelist: [],
      blacklist: [],
    },
    mcp: { servers: [] },
  };
}

function makeStore(config: AppConfig) {
  return configureStore({
    reducer: { settings: settingsReducer },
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

describe('ModelSelector (Google-style unified trigger + Thinking effort flyout)', () => {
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

  it('shows deduplicated short model name and muted inline thinking effort on trigger', () => {
    const store = makeStore(makeConfig());
    act(() => {
      root.render(
        <Provider store={store}>
          <ModelSelector currentModel="nividia/nvidia/nemotron-3.5-lightning-30b-a3b" />
        </Provider>,
      );
    });

    expect(container.querySelector('.model-selector-name')?.textContent).toBe(
      'nemotron-3.5-lightning-30b-a3b',
    );
    expect(container.querySelector('.model-selector-effort')?.textContent).toBe('High');
  });

  it('auto-previews Thinking effort submenu on open and updates effort via patch_model_settings', async () => {
    const initial = makeConfig();
    const store = makeStore(initial);

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'patch_model_settings') {
        const next = makeConfig();
        const patch = args?.patch as { thinking_enabled?: boolean; reasoning_effort?: string | null };
        const model = next.providers.nividia.models['nvidia/nemotron-3.5-lightning-30b-a3b'];
        model.thinking_enabled = patch.thinking_enabled ?? model.thinking_enabled;
        model.reasoning_effort = patch.reasoning_effort ?? undefined;
        return next;
      }
      if (cmd === 'resolve_all_model_capabilities') return {};
      return undefined;
    });

    act(() => {
      root.render(
        <Provider store={store}>
          <ModelSelector currentModel="nividia/nvidia/nemotron-3.5-lightning-30b-a3b" />
        </Provider>,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>('.model-selector');
    act(() => {
      trigger?.click();
    });

    // Submenu should be immediately visible for the active thinking-capable model.
    const submenu = container.querySelector('.model-submenu');
    expect(submenu).not.toBeNull();
    expect(submenu?.textContent).toContain('Thinking effort');

    const extraHighBtn = Array.from(
      submenu?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? [],
    ).find((b) => b.textContent?.includes('Extra High'));
    expect(extraHighBtn).toBeDefined();

    await act(async () => {
      extraHighBtn?.click();
    });

    expect(invokeMock).toHaveBeenCalledWith('patch_model_settings', {
      modelKey: 'nividia/nvidia/nemotron-3.5-lightning-30b-a3b',
      patch: { thinking_enabled: true, reasoning_effort: 'xhigh' },
      alsoSwitch: false,
    });
    expect(container.querySelector('.model-selector-effort')?.textContent).toBe('Extra High');
  });

  it('hides inline thinking effort on trigger for known non-thinking models', () => {
    const store = makeStore(makeConfig());
    act(() => {
      root.render(
        <Provider store={store}>
          <ModelSelector currentModel="openai/gpt-4o-mini" />
        </Provider>,
      );
    });

    expect(container.querySelector('.model-selector-name')?.textContent).toBe('gpt-4o-mini');
    expect(container.querySelector('.model-selector-effort')).toBeNull();
  });
});
