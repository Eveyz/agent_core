import { describe, expect, it } from 'vitest';
import type { AppConfig, ProviderConfig } from './settingsSlice';
import {
  hasConfiguredProvider,
  isLocalBaseUrl,
  isUntouchedDefaultScaffold,
} from './providerReadiness';

function makeProvider(overrides: Partial<ProviderConfig> = {}): ProviderConfig {
  return {
    name: 'default',
    base_url: 'https://api.openai.com/v1',
    api_key: '',
    max_context_tokens: 128_000,
    react_enabled: true,
    max_iterations: 100,
    request_timeout_secs: 1800,
    models: {
      default: { model_id: 'gpt-4o-mini', thinking_enabled: false },
    },
    ...overrides,
  };
}

function makeConfig(providers: Record<string, ProviderConfig>): AppConfig {
  return {
    default_model: 'default/default',
    providers,
    permissions: {
      mode: 'standard',
      rules: [],
      whitelist: [],
      blacklist: [],
    },
    mcp: { servers: [] },
  };
}

describe('providerReadiness', () => {
  it('returns false for untouched fresh default scaffold with empty api_key', () => {
    const scaffold = makeProvider();
    const config = makeConfig({ default: scaffold });
    expect(hasConfiguredProvider(config)).toBe(false);
    expect(isUntouchedDefaultScaffold('default', scaffold)).toBe(true);
  });

  it('returns true when a cloud provider has a non-empty api_key and model', () => {
    const openai = makeProvider({ name: 'OpenAI', api_key: 'sk-live-123' });
    expect(hasConfiguredProvider(makeConfig({ openai }))).toBe(true);
    expect(isUntouchedDefaultScaffold('default', openai)).toBe(false);
  });

  it('returns true for local Ollama/LM Studio providers with no api_key', () => {
    const ollama = makeProvider({
      name: 'Ollama',
      preset_id: 'ollama',
      base_url: 'http://localhost:11434/v1',
      api_key: '',
    });
    expect(isLocalBaseUrl('http://localhost:11434/v1')).toBe(true);
    expect(isLocalBaseUrl('http://127.0.0.1:1234/v1')).toBe(true);
    expect(hasConfiguredProvider(makeConfig({ ollama }))).toBe(true);

    // Local provider with 0 models is not ready yet
    const emptyOllama = makeProvider({
      name: 'Ollama',
      preset_id: 'ollama',
      base_url: 'http://localhost:11434/v1',
      api_key: '',
      models: {},
    });
    expect(hasConfiguredProvider(makeConfig({ ollama: emptyOllama }))).toBe(false);
  });
});
