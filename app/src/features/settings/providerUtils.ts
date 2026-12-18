import type {
  ApiMode,
  DiscoveredModel,
  ProviderConfig,
  ProviderModelEntry,
  ProviderPresetInfo,
} from './settingsSlice';
import { resolveSupportsImages } from '../../utils/modelCapabilities';
import { shortModelLabel } from '../../components/agents/agentIdentity';

export interface ModelRow {
  key: string;
  model_id: string;
  display_name?: string;
  temperature?: number;
  max_tokens?: number;
  system_prompt?: string;
  max_context_tokens?: number;
  reasoning_effort?: string;
  thinking_enabled?: boolean;
  supports_images?: boolean;
  supports_thinking?: boolean;
  effort_levels?: string[];
  api_mode?: ApiMode;
  prompt_cache_ttl?: string;
}

export interface ProviderFormData {
  provider_key: string;
  provider_name: string;
  preset_id?: string;
  api_mode?: ApiMode;
  base_url: string;
  api_key: string;
  models: ModelRow[];
}

export const EMPTY_PROVIDER_FORM: ProviderFormData = {
  provider_key: '',
  provider_name: '',
  preset_id: 'custom',
  api_mode: undefined,
  base_url: '',
  api_key: '',
  models: [{ key: '', model_id: '' }],
};

export type ModelFilterMode = 'chat' | 'thinking' | 'vision' | 'all';

export const API_MODE_OPTIONS: ReadonlyArray<{ value: ApiMode | ''; label: string }> = [
  { value: '', label: 'Auto (Recommended)' },
  { value: 'chat_completions', label: 'OpenAI Chat Completions' },
  { value: 'responses', label: 'OpenAI Responses API' },
  { value: 'anthropic_messages', label: 'Anthropic Messages' },
];

export function extractHost(url?: string): string {
  if (!url) return 'No endpoint';
  try {
    return new URL(url).host;
  } catch {
    return url.replace(/^https?:\/\//, '').split('/')[0] || url;
  }
}

export function providerMonogram(name: string): string {
  const cleaned = name.trim();
  if (!cleaned) return 'P';
  const parts = cleaned.split(/[\s_\-./]+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0] ?? ''}${parts[1][0] ?? ''}`.toUpperCase();
  }
  return cleaned.slice(0, 2).toUpperCase();
}

export function formatTokenCount(tokens?: number | null): string | null {
  if (!tokens || tokens <= 0) return null;
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (tokens >= 1_000) {
    return `${Math.round(tokens / 1_000)}k`;
  }
  return String(tokens);
}

export function uniqueProviderKey(
  base: string,
  existing: Record<string, ProviderConfig>,
): string {
  const clean = base.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, '-') || 'custom';
  if (!existing[clean]) return clean;
  let i = 2;
  while (existing[`${clean}-${i}`]) i += 1;
  return `${clean}-${i}`;
}

export function matchPresetForProvider(
  provider: ProviderConfig,
  presets: ProviderPresetInfo[],
): ProviderPresetInfo | null {
  if (provider.preset_id && provider.preset_id !== 'custom') {
    const exact = presets.find((p) => p.id === provider.preset_id);
    if (exact) return exact;
  }
  const urlLower = (provider.base_url || '').toLowerCase();
  if (!urlLower) return null;
  return (
    presets.find((p) =>
      p.host_patterns.some((pat) => urlLower.includes(pat.toLowerCase())),
    ) ?? null
  );
}

export function discoveredModelToEntry(model: DiscoveredModel): ProviderModelEntry {
  const defaultEffort =
    model.supports_thinking && model.effort_levels.length > 0
      ? model.effort_levels.includes('medium')
        ? 'medium'
        : model.effort_levels[0]
      : undefined;
  return {
    model_id: model.model_id,
    display_name: model.display_name !== model.suggested_key ? model.display_name : undefined,
    max_context_tokens: model.context_tokens || undefined,
    max_tokens: model.max_output_tokens || undefined,
    thinking_enabled: model.supports_thinking,
    reasoning_effort: defaultEffort,
    supports_images: model.supports_images,
    supports_thinking: model.supports_thinking,
    effort_levels: model.effort_levels.length > 0 ? model.effort_levels : undefined,
  };
}

export function modelRowToEntry(row: ModelRow): ProviderModelEntry {
  return {
    model_id: row.model_id,
    display_name: row.display_name || undefined,
    temperature: row.temperature,
    max_context_tokens: row.max_context_tokens || undefined,
    max_tokens: row.max_tokens || undefined,
    system_prompt: row.system_prompt,
    reasoning_effort: row.reasoning_effort || undefined,
    thinking_enabled: row.thinking_enabled || false,
    supports_images: row.supports_images,
    supports_thinking: row.supports_thinking,
    effort_levels:
      row.effort_levels && row.effort_levels.length > 0 ? row.effort_levels : undefined,
    api_mode: row.api_mode,
    prompt_cache_ttl: row.prompt_cache_ttl,
  };
}

export function manualModelToEntry(rawId: string): { key: string; entry: ProviderModelEntry } {
  const modelId = rawId.trim();
  const key = shortModelLabel(modelId) || modelId;
  return {
    key,
    entry: {
      model_id: modelId,
      thinking_enabled: false,
      supports_images: resolveSupportsImages(modelId),
    },
  };
}

export function synthesizeFallbackModels(preset: ProviderPresetInfo): DiscoveredModel[] {
  return preset.recommended_models.map((rm) => ({
    model_id: rm.model_id,
    suggested_key: rm.key,
    display_name: rm.label,
    context_tokens: 128_000,
    supports_thinking: false,
    always_thinking: false,
    effort_levels: [],
    supports_images: resolveSupportsImages(rm.model_id),
    context_presets: [],
    is_chat_model: true,
    recommended: true,
    source: 'fallback',
  }));
}

export function pickInitialDiscoveredIds(models: DiscoveredModel[]): string[] {
  const chatModels = models.filter((m) => m.is_chat_model);
  const pool = chatModels.length > 0 ? chatModels : models;
  const recommended = pool.filter((m) => m.recommended).slice(0, 4);
  const picks = recommended.length > 0 ? recommended : pool.slice(0, 3);
  return picks.map((m) => m.model_id);
}

export function resolveProviderApiKey(
  apiKey: string,
  preset?: ProviderPresetInfo | null,
): string {
  // Never persist a stale cloud API key onto a local no-key preset (e.g. Ollama / LM Studio).
  if (preset && !preset.requires_api_key) return preset.id;
  return apiKey.trim();
}

export function resolveProviderApiMode(
  selectedMode: ApiMode | '' | undefined,
  preset?: ProviderPresetInfo | null,
): ApiMode | undefined {
  if (selectedMode) return selectedMode;
  return preset?.default_api_mode || undefined;
}

export function sourceBadgeLabel(source: DiscoveredModel['source']): string | null {
  switch (source) {
    case 'provider_api':
      return 'Live API';
    case 'public_catalog':
      return 'Catalog';
    case 'builtin_registry':
      return 'Verified';
    default:
      return null;
  }
}

export function categoryHeading(cat: ProviderPresetInfo['category']): string {
  switch (cat) {
    case 'official':
      return 'Official Providers';
    case 'aggregator':
      return 'Gateways & Inference';
    case 'china':
      return 'China Cloud';
    case 'local':
      return 'Local Models';
  }
}
