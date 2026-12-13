// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import settingsReducer, {
  type AppConfig,
  type ProviderPresetInfo,
} from '../../features/settings/settingsSlice';
import { OnboardingView } from './OnboardingView';

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(async () => null),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    i18n: { language: 'en', changeLanguage: vi.fn() },
    t: (_key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? _key,
  }),
}));

const MOCK_PRESETS: ProviderPresetInfo[] = [
  {
    id: 'openai',
    display_name: 'OpenAI',
    description: 'OpenAI official API',
    category: 'official',
    default_base_url: 'https://api.openai.com/v1',
    regional_urls: [],
    default_api_mode: 'responses',
    auth_kind: 'bearer',
    env_var_hint: 'OPENAI_API_KEY',
    requires_api_key: true,
    discovery_mode: 'openai_models',
    thinking_wire: 'openai_reasoning',
    key_url: 'https://platform.openai.com/api-keys',
    docs_url: 'https://platform.openai.com/docs',
    host_patterns: ['api.openai.com'],
    recommended_models: [{ model_id: 'gpt-4o', key: 'gpt-4o', label: 'GPT-4o' }],
  },
  {
    id: 'ollama',
    display_name: 'Ollama',
    description: 'Local Ollama',
    category: 'local',
    default_base_url: 'http://localhost:11434/v1',
    regional_urls: [],
    default_api_mode: 'chat_completions',
    auth_kind: 'none',
    env_var_hint: '',
    requires_api_key: false,
    discovery_mode: 'ollama_tags',
    thinking_wire: 'none',
    key_url: '',
    docs_url: '',
    host_patterns: ['localhost:11434'],
    recommended_models: [],
  },
];

function makeFreshConfig(): AppConfig {
  return {
    default_model: 'default/default',
    providers: {
      default: {
        name: 'default',
        base_url: 'https://api.openai.com/v1',
        api_key: '',
        max_context_tokens: 128_000,
        react_enabled: true,
        max_iterations: 100,
        request_timeout_secs: 60,
        models: {
          default: { model_id: 'gpt-4o-mini', thinking_enabled: false },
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
}

function makeStore(config: AppConfig) {
  return configureStore({
    reducer: { settings: settingsReducer },
    preloadedState: {
      settings: {
        isOpen: false,
        activeTab: 'general' as const,
        config,
        providerPresets: MOCK_PRESETS,
        modelCapabilities: {},
        loading: false,
        saving: false,
        error: null,
        appearance: 'system' as const,
        themePreset: 'warm-paper' as const,
        fontPreset: 'editorial-serif' as const,
        fontSize: 'default' as const,
        agentTrace: 'concise' as const,
        onboardingDismissed: false,
        onboardingReplaying: false,
      },
    },
  });
}

describe('OnboardingView (2-step inline setup)', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    invokeMock.mockReset();
    localStorage.clear();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('connects a provider, removes the empty default scaffold, advances to step 2, and finishes', async () => {
    const store = makeStore(makeFreshConfig());
    let savedConfigPayload: AppConfig | null = null;

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'discover_provider_models') {
        return {
          models: [
            {
              model_id: 'gpt-4o',
              suggested_key: 'gpt-4o',
              display_name: 'GPT-4o',
              context_tokens: 128_000,
              supports_thinking: false,
              always_thinking: false,
              effort_levels: [],
              supports_images: true,
              context_presets: [],
              is_chat_model: true,
              recommended: true,
              source: 'provider_api',
            },
          ],
          discovery_source: 'provider_api',
          catalog_used: true,
          latency_ms: 42,
        };
      }
      if (cmd === 'save_config') {
        savedConfigPayload = args?.config as AppConfig;
        return undefined;
      }
      if (cmd === 'switch_model') {
        return undefined;
      }
      if (cmd === 'set_permission_level') {
        return {
          ...(savedConfigPayload ?? makeFreshConfig()),
          permissions: {
            mode: String(args?.mode ?? 'standard'),
            auto_allow_up_to: (args?.autoAllowUpTo as string) ?? undefined,
            rules: [],
            whitelist: [],
            blacklist: [],
          },
        };
      }
      return undefined;
    });

    act(() => {
      root.render(
        <Provider store={store}>
          <OnboardingView />
        </Provider>,
      );
    });

    // Enter API key and trigger discovery via form submit
    const keyInput = container.querySelector<HTMLInputElement>('input[name="apiKey"]');
    expect(keyInput).not.toBeNull();
    act(() => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
      setter?.call(keyInput, 'sk-test-valid-key');
      keyInput?.dispatchEvent(new Event('input', { bubbles: true }));
    });

    const form = container.querySelector<HTMLFormElement>('form');
    await act(async () => {
      form?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'discover_provider_models',
      expect.objectContaining({
        request: expect.objectContaining({
          preset_id: 'openai',
          api_key: 'sk-test-valid-key',
        }),
      }),
    );
    expect(container.textContent).toContain('GPT-4o');

    // Click Save & continue
    const continueBtn = container.querySelector<HTMLButtonElement>('.onboarding-btn-primary');
    expect(continueBtn?.disabled).toBe(false);
    await act(async () => {
      continueBtn?.click();
    });

    // Empty `default` scaffold should be stripped and `openai/gpt-4o` set as default
    expect(savedConfigPayload).not.toBeNull();
    expect(savedConfigPayload!.providers.default).toBeUndefined();
    expect(savedConfigPayload!.providers.openai?.api_key).toBe('sk-test-valid-key');
    expect(savedConfigPayload!.default_model).toBe('openai/gpt-4o');

    // Now on Step 2
    expect(container.textContent).toContain('Set your comfort level');

    // Finish onboarding
    const finishBtn = container.querySelector<HTMLButtonElement>('.onboarding-btn-primary');
    act(() => {
      finishBtn?.click();
    });
    expect(store.getState().settings.onboardingDismissed).toBe(true);
    expect(store.getState().settings.onboardingReplaying).toBe(false);
  });
});
