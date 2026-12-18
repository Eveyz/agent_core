import { createSelector } from '@reduxjs/toolkit';
import type { AppConfig, ProviderConfig } from './settingsSlice';

const LOCAL_HOST_PATTERNS = [
  'localhost',
  '127.0.0.1',
  '::1',
  '0.0.0.0',
  'host.docker.internal',
];

export function isLocalBaseUrl(baseUrl?: string | null): boolean {
  const lower = (baseUrl ?? '').trim().toLowerCase();
  if (!lower) return false;
  return LOCAL_HOST_PATTERNS.some((host) => lower.includes(host));
}

export function isLocalProvider(provider: ProviderConfig): boolean {
  if (provider.preset_id === 'ollama' || provider.preset_id === 'lmstudio') {
    return true;
  }
  return isLocalBaseUrl(provider.base_url);
}

/**
 * True when a provider has at least one model and either a non-empty API key
 * (including `${ENV_VAR}` references) or targets a local no-key runtime.
 */
export function isProviderUsable(provider: ProviderConfig): boolean {
  const hasModels = Object.keys(provider.models || {}).length > 0;
  if (!hasModels) return false;
  if ((provider.api_key ?? '').trim().length > 0) return true;
  return isLocalProvider(provider);
}

/**
 * True when the loaded configuration has at least one ready-to-call provider.
 * Returns `false` on a brand-new `default_scaffold_config()` where `default`
 * has an empty `api_key`.
 */
export function hasConfiguredProvider(config: AppConfig | null | undefined): boolean {
  if (!config?.providers) return false;
  return Object.values(config.providers).some(isProviderUsable);
}

/**
 * Memoized Redux selector for provider readiness. Returns `true` before
 * config finishes loading so onboarding / setup banners never flash early.
 */
export const selectHasUsableProvider = createSelector(
  [
    (state: { settings: { config: AppConfig | null } }) => state.settings.config !== null,
    (state: { settings: { config: AppConfig | null } }) => state.settings.config?.providers,
  ],
  (hasConfig, providers): boolean => {
    if (!hasConfig) return true;
    if (!providers) return false;
    return Object.values(providers).some(isProviderUsable);
  },
);

/**
 * Detect the untouched initial scaffold entry created by `load_or_init_default`
 * so onboarding can remove it cleanly once the user adds a real provider.
 */
export function isUntouchedDefaultScaffold(
  providerKey: string,
  provider: ProviderConfig,
): boolean {
  if (providerKey !== 'default') return false;
  if ((provider.api_key ?? '').trim().length > 0) return false;
  const base = (provider.base_url ?? '').trim().replace(/\/+$/, '').toLowerCase();
  return base === 'https://api.openai.com/v1' || base === '';
}
