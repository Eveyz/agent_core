import { createSlice, createAsyncThunk, PayloadAction } from '@reduxjs/toolkit';
import { invoke } from '@tauri-apps/api/core';
import {
  APPEARANCE_STORAGE_KEY,
  FONT_PRESET_STORAGE_KEY,
  FONT_SIZE_STORAGE_KEY,
  THEME_PRESET_STORAGE_KEY,
  loadAppearance,
  loadFontPreset,
  loadFontSize,
  loadThemePreset,
  normalizeAppearance,
  normalizeFontPreset,
  normalizeFontSize,
  normalizeThemePreset,
  type AppearanceMode,
  type FontPresetId,
  type FontSizeId,
  type ThemePresetId,
} from './themePresets';

import type { ModelCapabilities } from '../../utils/modelCapabilities';

export type ApiMode = 'chat_completions' | 'responses' | 'anthropic_messages';

export interface ProviderModelEntry {
  model_id: string;
  temperature?: number;
  max_tokens?: number;
  system_prompt?: string;
  max_context_tokens?: number;
  reasoning_effort?: string;
  thinking_enabled?: boolean;
  /** Override vision support. Undefined → curated registry (unknown → false). */
  supports_images?: boolean;
  api_mode?: ApiMode;
  prompt_cache_ttl?: string;
  display_name?: string;
  /** Model capability: whether this model supports thinking/reasoning. */
  supports_thinking?: boolean;
  /** Model capability: supported effort levels populated from discovery/catalog. */
  effort_levels?: string[];
}

export interface ProviderConfig {
  name: string;
  base_url: string;
  api_key: string;
  preset_id?: string;
  api_mode?: ApiMode;
  max_context_tokens: number;
  temperature?: number;
  max_tokens?: number;
  react_enabled: boolean;
  system_prompt?: string;
  max_iterations: number;
  request_timeout_secs: number;
  models: Record<string, ProviderModelEntry>;
}

export interface RegionalEndpoint {
  id: string;
  label: string;
  base_url: string;
}

export interface RecommendedModel {
  model_id: string;
  key: string;
  label: string;
}

export interface ProviderPresetInfo {
  id: string;
  display_name: string;
  description: string;
  category: 'official' | 'aggregator' | 'china' | 'local';
  default_base_url: string;
  regional_urls: RegionalEndpoint[];
  default_api_mode: ApiMode;
  auth_kind: 'bearer' | 'anthropic_x_api_key' | 'none';
  env_var_hint: string;
  requires_api_key: boolean;
  discovery_mode: string;
  thinking_wire: string;
  key_url: string;
  docs_url: string;
  host_patterns: string[];
  recommended_models: RecommendedModel[];
}

export interface DiscoveredModel {
  model_id: string;
  suggested_key: string;
  display_name: string;
  owned_by?: string;
  context_tokens: number;
  max_output_tokens?: number;
  supports_thinking: boolean;
  always_thinking: boolean;
  effort_levels: string[];
  supports_images: boolean;
  context_presets: number[];
  is_chat_model: boolean;
  recommended: boolean;
  source: 'provider_api' | 'public_catalog' | 'builtin_registry' | 'fallback';
}

export interface DiscoverModelsResponse {
  models: DiscoveredModel[];
  matched_preset_id?: string;
  discovery_source: string;
  catalog_used: boolean;
  warning?: string;
  latency_ms: number;
}

export interface ConnectionTestResponse {
  ok: boolean;
  latency_ms: number;
  model_count?: number;
  message: string;
}

export interface ReflectionConfig {
  enabled?: boolean;
  trigger_message_count?: number;
  reflection_model?: string;
}

export interface MemoryConfig {
  db_path: string;
  embedding_model: string;
  max_core_blocks: number;
  default_block_max_chars: number;
  consolidation_enabled: boolean;
  embedding_enabled?: boolean;
  mode?: string;
  proactive_recall?: boolean;
  reflection?: ReflectionConfig;
}

export interface ToolPermissionPattern {
  tool_pattern: string;
  commands?: string[] | null;
  paths?: string[] | null;
  hosts?: string[] | null;
}

export interface PermissionRule {
  pattern?: ToolPermissionPattern;
  tool_pattern?: string;
  level: string;
}

export interface WhitelistEntry {
  pattern?: ToolPermissionPattern;
  tool_pattern?: string;
  commands?: string[];
  scope?: string | { Duration?: string } | { Task?: string };
  max_danger?: string;
  hit_count?: number;
  created_at?: string;
  expires_at?: string | null;
}

export interface BlacklistEntry {
  tool_pattern: string;
  commands?: string[] | null;
  paths?: string[] | null;
  hosts?: string[] | null;
}

export interface PermissionConfig {
  mode: string;
  auto_allow_up_to?: string;
  sandbox_mode?: 'workspace_write' | 'read_only' | 'off' | string;
  scrub_sensitive_env?: boolean;
  env_passthrough?: string[];
  sandbox_paths?: string[];
  protected_paths?: string[];
  rules: PermissionRule[];
  whitelist: WhitelistEntry[];
  blacklist: BlacklistEntry[];
}

export interface PermissionAuditStats {
  total: number;
  allowed: number;
  denied: number;
  asked: number;
}

export interface PermissionAuditEntry {
  timestamp: string;
  tool_name: string;
  tool_input_summary: string;
  decision: string;
  rule_source: string;
  matched_rule: string;
  danger_level: string;
  reason?: string | null;
}

export interface PermissionGovernanceSnapshot {
  mode: string;
  auto_allow_up_to?: string | null;
  sandbox_mode: 'workspace_write' | 'read_only' | 'off' | string;
  os_sandbox_available: boolean;
  os_sandbox_backend: string;
  scrub_sensitive_env: boolean;
  sandbox_paths: string[];
  protected_paths: string[];
  session_whitelist: WhitelistEntry[];
  project_whitelist: WhitelistEntry[];
  global_whitelist: WhitelistEntry[];
  blacklist: ToolPermissionPattern[];
  config_rules: PermissionRule[];
  audit_stats?: PermissionAuditStats | null;
  recent_audit: PermissionAuditEntry[];
}

export interface McpServerConfig {
  name: string;
  transport?: string;
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  /** HTTP headers for sse/http transports (e.g. Authorization). */
  headers?: Record<string, string>;
  url?: string;
  enabled?: boolean;
}

export interface McpConfig {
  servers: McpServerConfig[];
}

export interface AppConfig {
  default_model: string;
  providers: Record<string, ProviderConfig>;
  memory?: MemoryConfig;
  permissions: PermissionConfig;
  mcp: McpConfig;
  reflector_enabled?: boolean;
  btw_model?: string;
  learn_model?: string;
  coordinator_model?: string;
  max_run_tokens?: number;
}

/** UI-only: whether to render thinking blocks. Does not affect storage or model APIs. */
export type AgentTraceMode = 'concise' | 'verbose';

function loadAgentTrace(): AgentTraceMode {
  try {
    const raw = localStorage.getItem('agent_core_agent_trace');
    return raw === 'verbose' ? 'verbose' : 'concise';
  } catch {
    return 'concise';
  }
}

const ONBOARDING_DISMISSED_KEY = 'agverse_onboarding_dismissed';

function loadOnboardingDismissed(): boolean {
  try {
    return localStorage.getItem(ONBOARDING_DISMISSED_KEY) === '1';
  } catch {
    return false;
  }
}

interface SettingsState {
  isOpen: boolean;
  activeTab: 'general' | 'provider' | 'memory' | 'mcp' | 'skills' | 'permissions';
  config: AppConfig | null;
  providerPresets: ProviderPresetInfo[];
  modelCapabilities: Record<string, ModelCapabilities>;
  loading: boolean;
  saving: boolean;
  error: string | null;
  appearance: AppearanceMode;
  themePreset: ThemePresetId;
  fontPreset: FontPresetId;
  fontSize: FontSizeId;
  agentTrace: AgentTraceMode;
  onboardingDismissed?: boolean;
  onboardingReplaying?: boolean;
}

const initialState: SettingsState = {
  isOpen: false,
  activeTab: 'general',
  config: null,
  providerPresets: [],
  modelCapabilities: {},
  loading: false,
  saving: false,
  error: null,
  appearance: loadAppearance(),
  themePreset: loadThemePreset(),
  fontPreset: loadFontPreset(),
  fontSize: loadFontSize(),
  agentTrace: loadAgentTrace(),
  onboardingDismissed: loadOnboardingDismissed(),
  onboardingReplaying: false,
};

function normalizeProviderModel(raw: Record<string, unknown>): ProviderModelEntry {
  return {
    model_id: (raw.model_id as string) ?? '',
    temperature: (raw.temperature as number) ?? undefined,
    max_tokens: (raw.max_tokens as number) ?? undefined,
    system_prompt: (raw.system_prompt as string) ?? undefined,
    max_context_tokens: (raw.max_context_tokens as number) ?? undefined,
    reasoning_effort: (raw.reasoning_effort as string) ?? undefined,
    thinking_enabled: (raw.thinking_enabled as boolean) ?? false,
    supports_images:
      typeof raw.supports_images === 'boolean' ? raw.supports_images : undefined,
    api_mode: (raw.api_mode as ApiMode) ?? undefined,
    prompt_cache_ttl: (raw.prompt_cache_ttl as string) ?? undefined,
    display_name: (raw.display_name as string) ?? undefined,
    supports_thinking:
      typeof raw.supports_thinking === 'boolean' ? raw.supports_thinking : undefined,
    effort_levels: Array.isArray(raw.effort_levels)
      ? (raw.effort_levels as string[])
      : undefined,
  };
}

function normalizeProvider(raw: Record<string, unknown>): ProviderConfig {
  const rawModels = (raw.models as Record<string, unknown>) ?? {};
  const models: Record<string, ProviderModelEntry> = {};
  for (const [key, value] of Object.entries(rawModels)) {
    models[key] = normalizeProviderModel(value as Record<string, unknown>);
  }
  return {
    name: (raw.name as string) ?? '',
    base_url: (raw.base_url as string) ?? '',
    api_key: (raw.api_key as string) ?? '',
    preset_id: (raw.preset_id as string) ?? undefined,
    api_mode: (raw.api_mode as ApiMode) ?? undefined,
    max_context_tokens: (raw.max_context_tokens as number) ?? 128000,
    temperature: (raw.temperature as number) ?? undefined,
    max_tokens: (raw.max_tokens as number) ?? undefined,
    react_enabled: (raw.react_enabled as boolean) ?? true,
    system_prompt: (raw.system_prompt as string) ?? undefined,
    max_iterations: (raw.max_iterations as number) ?? 100,
    request_timeout_secs: (raw.request_timeout_secs as number) ?? 1800,
    models,
  };
}

function normalizeMemory(raw: Record<string, unknown>): MemoryConfig {
  const reflection = (raw.reflection as Record<string, unknown>) ?? {};
  return {
    db_path: (raw.db_path as string) ?? '~/.agverse/memory.db',
    embedding_model: (raw.embedding_model as string) ?? 'BAAI/bge-small-en-v1.5',
    max_core_blocks: (raw.max_core_blocks as number) ?? 5,
    default_block_max_chars: (raw.default_block_max_chars as number) ?? 2000,
    consolidation_enabled: (raw.consolidation_enabled as boolean) ?? true,
    embedding_enabled: (raw.embedding_enabled as boolean) ?? true,
    mode: (raw.mode as string) ?? 'standard',
    proactive_recall:
      typeof raw.proactive_recall === 'boolean' ? raw.proactive_recall : undefined,
    reflection: {
      enabled: typeof reflection.enabled === 'boolean' ? reflection.enabled : undefined,
      trigger_message_count: (reflection.trigger_message_count as number) ?? 20,
      reflection_model: (reflection.reflection_model as string) ?? undefined,
    },
  };
}

function normalizeConfig(raw: Record<string, unknown>): AppConfig {
  const rawProviders = (raw.providers as Record<string, unknown>) ?? {};
  const providers: Record<string, ProviderConfig> = {};
  for (const [key, value] of Object.entries(rawProviders)) {
    providers[key] = normalizeProvider(value as Record<string, unknown>);
  }
  const rawPerms = (raw.permissions as Record<string, unknown>) ?? {};
  const rawMcp = (raw.mcp as Record<string, unknown>) ?? {};
  return {
    default_model: (raw.default_model as string) ?? '',
    providers,
    memory: raw.memory ? normalizeMemory(raw.memory as Record<string, unknown>) : undefined,
    permissions: {
      mode: (rawPerms.mode as string) ?? 'standard',
      auto_allow_up_to: (rawPerms.auto_allow_up_to as string) ?? undefined,
      rules: (rawPerms.rules as PermissionRule[]) ?? [],
      whitelist: (rawPerms.whitelist as WhitelistEntry[]) ?? [],
      blacklist: (rawPerms.blacklist as BlacklistEntry[]) ?? [],
    },
    mcp: {
      servers: (rawMcp.servers as McpServerConfig[]) ?? [],
    },
    reflector_enabled:
      typeof raw.reflector_enabled === 'boolean' ? raw.reflector_enabled : undefined,
    btw_model: (raw.btw_model as string) ?? undefined,
    learn_model: (raw.learn_model as string) ?? undefined,
    coordinator_model: (raw.coordinator_model as string) ?? undefined,
    max_run_tokens: typeof raw.max_run_tokens === 'number' ? raw.max_run_tokens : undefined,
  };
}

export const fetchProviderPresets = createAsyncThunk(
  'settings/fetchProviderPresets',
  async (_, { rejectWithValue }) => {
    try {
      return await invoke<ProviderPresetInfo[]>('list_provider_presets');
    } catch (e) {
      return rejectWithValue(String(e));
    }
  },
);

export const fetchModelCapabilities = createAsyncThunk(
  'settings/fetchModelCapabilities',
  async (_, { rejectWithValue }) => {
    try {
      return await invoke<Record<string, ModelCapabilities>>('resolve_all_model_capabilities');
    } catch (e) {
      return rejectWithValue(String(e));
    }
  },
);

export const fetchConfig = createAsyncThunk(
  'settings/fetchConfig',
  async (_, { dispatch, rejectWithValue }) => {
    try {
      const raw = await invoke<Record<string, unknown>>('get_config');
      const normalized = normalizeConfig(raw);
      void dispatch(fetchModelCapabilities());
      return normalized;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  },
);

export const saveConfig = createAsyncThunk(
  'settings/saveConfig',
  async (config: AppConfig, { dispatch, rejectWithValue }) => {
    try {
      await invoke('save_config', { config });
      void dispatch(fetchModelCapabilities());
      return config;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  },
);

export const switchModel = createAsyncThunk(
  'settings/switchModel',
  async (
    { modelKey, currentConfig }: { modelKey: string; currentConfig: AppConfig },
    { dispatch, rejectWithValue }
  ) => {
    dispatch(setDefaultModel(modelKey));
    const newConfig = { ...currentConfig, default_model: modelKey };
    // Switch the runtime model first; if that succeeds, persist to config.
    // This avoids the config/runtime inconsistency where save_config succeeds
    // but switch_model fails (P2-2).
    try {
      await invoke('switch_model', { name: modelKey });
    } catch (e) {
      dispatch(setDefaultModel(currentConfig.default_model));
      return rejectWithValue(String(e));
    }
    try {
      await invoke('save_config', { config: newConfig });
    } catch (e) {
      // Runtime switched but config not saved — not critical, log and proceed.
      console.warn('Model switched but config save failed:', e);
    }
    return newConfig;
  }
);

export type ModelSettingPatch = {
  thinking_enabled?: boolean;
  reasoning_effort?: string | null;
  max_context_tokens?: number;
  max_tokens?: number;
  supports_images?: boolean;
  supports_thinking?: boolean;
  effort_levels?: string[];
  display_name?: string;
  api_mode?: ApiMode;
};

/** Patch a provider model entry and persist to config (chat menu / thinking selector / settings). */
export const updateModelSettings = createAsyncThunk(
  'settings/updateModelSettings',
  async (
    {
      modelKey,
      patch,
      currentConfig,
      alsoSwitch = false,
    }: {
      modelKey: string;
      patch: ModelSettingPatch;
      currentConfig: AppConfig;
      alsoSwitch?: boolean;
    },
    { dispatch, rejectWithValue }
  ) => {
    const slash = modelKey.indexOf('/');
    if (slash < 0) return rejectWithValue('Invalid model key');
    const providerKey = modelKey.slice(0, slash);
    const entryKey = modelKey.slice(slash + 1);
    const provider = currentConfig.providers[providerKey];
    if (!provider?.models[entryKey]) return rejectWithValue('Model not found');

    try {
      const updatedRaw = await invoke<Record<string, unknown>>('patch_model_settings', {
        modelKey,
        patch,
        alsoSwitch,
      });
      if (updatedRaw && typeof updatedRaw === 'object' && 'providers' in updatedRaw) {
        void dispatch(fetchModelCapabilities());
        return normalizeConfig(updatedRaw);
      }
    } catch (patchErr) {
      // Fallback for mocked/legacy environments without patch_model_settings
      const msg = String(patchErr);
      if (!msg.toLowerCase().includes('unknown') && !msg.toLowerCase().includes('not found')) {
        // Still try fallback only if command itself is unavailable
      }
    }

    const prev = provider.models[entryKey];
    const nextEntry: ProviderModelEntry = {
      ...prev,
      ...(patch.thinking_enabled !== undefined
        ? { thinking_enabled: patch.thinking_enabled }
        : {}),
      ...(patch.reasoning_effort !== undefined
        ? { reasoning_effort: patch.reasoning_effort ?? undefined }
        : {}),
      ...(patch.max_context_tokens !== undefined
        ? { max_context_tokens: patch.max_context_tokens }
        : {}),
      ...(patch.max_tokens !== undefined ? { max_tokens: patch.max_tokens } : {}),
      ...(patch.supports_images !== undefined
        ? { supports_images: patch.supports_images }
        : {}),
      ...(patch.supports_thinking !== undefined
        ? { supports_thinking: patch.supports_thinking }
        : {}),
      ...(patch.effort_levels !== undefined ? { effort_levels: patch.effort_levels } : {}),
      ...(patch.display_name !== undefined ? { display_name: patch.display_name } : {}),
      ...(patch.api_mode !== undefined ? { api_mode: patch.api_mode } : {}),
    };

    const newConfig: AppConfig = {
      ...currentConfig,
      default_model: alsoSwitch ? modelKey : currentConfig.default_model,
      providers: {
        ...currentConfig.providers,
        [providerKey]: {
          ...provider,
          models: {
            ...provider.models,
            [entryKey]: nextEntry,
          },
        },
      },
    };

    try {
      await invoke('save_config', { config: newConfig });
      if (alsoSwitch || modelKey === currentConfig.default_model) {
        await invoke('switch_model', { name: modelKey });
      }
      return newConfig;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

/** Fast-path permission preset update from Chat toolbar or Settings > Permissions. */
export const setPermissionLevel = createAsyncThunk(
  'settings/setPermissionLevel',
  async (
    {
      mode,
      autoAllowUpTo,
      currentConfig,
    }: {
      mode: string;
      autoAllowUpTo?: string;
      currentConfig: AppConfig;
    },
    { rejectWithValue }
  ) => {
    try {
      const updatedRaw = await invoke<Record<string, unknown>>('set_permission_level', {
        mode,
        autoAllowUpTo: autoAllowUpTo ?? null,
      });
      if (updatedRaw && typeof updatedRaw === 'object' && 'permissions' in updatedRaw) {
        return normalizeConfig(updatedRaw);
      }
    } catch {
      // Fallback for mocked/legacy environments without set_permission_level
    }

    const nextConfig: AppConfig = {
      ...currentConfig,
      permissions: {
        ...currentConfig.permissions,
        mode,
        auto_allow_up_to: autoAllowUpTo,
      },
    };
    try {
      await invoke('save_config', { config: nextConfig });
      return nextConfig;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const settingsSlice = createSlice({
  name: 'settings',
  initialState,
  reducers: {
    setAppearance: (state, action: PayloadAction<AppearanceMode>) => {
      const next = normalizeAppearance(action.payload);
      state.appearance = next;
      try {
        if (next === 'system') {
          localStorage.removeItem(APPEARANCE_STORAGE_KEY);
        } else {
          localStorage.setItem(APPEARANCE_STORAGE_KEY, next);
        }
      } catch {
        // Storage may be unavailable in restricted contexts; keep in-memory state.
      }
    },
    setThemePreset: (state, action: PayloadAction<ThemePresetId>) => {
      const next = normalizeThemePreset(action.payload);
      state.themePreset = next;
      try {
        localStorage.setItem(THEME_PRESET_STORAGE_KEY, next);
      } catch {
        // Storage may be unavailable in restricted contexts; keep in-memory state.
      }
    },
    setFontPreset: (state, action: PayloadAction<FontPresetId>) => {
      const next = normalizeFontPreset(action.payload);
      state.fontPreset = next;
      try {
        localStorage.setItem(FONT_PRESET_STORAGE_KEY, next);
      } catch {
        // Storage may be unavailable in restricted contexts; keep in-memory state.
      }
    },
    setFontSize: (state, action: PayloadAction<FontSizeId>) => {
      const next = normalizeFontSize(action.payload);
      state.fontSize = next;
      try {
        localStorage.setItem(FONT_SIZE_STORAGE_KEY, next);
      } catch {
        // Storage may be unavailable in restricted contexts; keep in-memory state.
      }
    },
    setAgentTrace: (state, action: PayloadAction<AgentTraceMode>) => {
      state.agentTrace = action.payload;
      localStorage.setItem('agent_core_agent_trace', action.payload);
    },
    openSettings: (state) => {
      state.isOpen = true;
    },
    closeSettings: (state) => {
      state.isOpen = false;
    },
    openOnboarding: (state) => {
      state.onboardingReplaying = true;
      state.isOpen = false;
    },
    closeOnboarding: (state) => {
      state.onboardingReplaying = false;
    },
    dismissOnboarding: (state) => {
      state.onboardingDismissed = true;
      state.onboardingReplaying = false;
      try {
        localStorage.setItem(ONBOARDING_DISMISSED_KEY, '1');
      } catch {
        // ignore storage errors
      }
    },
    setActiveTab: (state, action: PayloadAction<SettingsState['activeTab']>) => {
      state.activeTab = action.payload;
    },
    upsertProvider: (state, action: PayloadAction<{ key: string; provider: ProviderConfig }>) => {
      if (!state.config) return;
      state.config.providers[action.payload.key] = action.payload.provider;
    },
    deleteProvider: (state, action: PayloadAction<string>) => {
      if (!state.config) return;
      const providerKey = action.payload;
      delete state.config.providers[providerKey];
      if (state.config.default_model.startsWith(providerKey + '/')) {
        const remaining = Object.entries(state.config.providers);
        if (remaining.length > 0) {
          const [firstKey, firstProvider] = remaining[0];
          const firstModelKey = Object.keys(firstProvider.models)[0] ?? '';
          state.config.default_model = firstModelKey ? `${firstKey}/${firstModelKey}` : '';
        } else {
          state.config.default_model = '';
        }
      }
    },
    setDefaultModel: (state, action: PayloadAction<string>) => {
      if (!state.config) return;
      state.config.default_model = action.payload;
    },
    updateProvider: (state, action: PayloadAction<{ oldKey: string; newKey: string; provider: ProviderConfig }>) => {
      if (!state.config) return;
      const { oldKey, newKey, provider } = action.payload;
      if (oldKey !== newKey) {
        delete state.config.providers[oldKey];
        if (state.config.default_model.startsWith(oldKey + '/')) {
          state.config.default_model = state.config.default_model.replace(oldKey + '/', newKey + '/');
        }
      }
      state.config.providers[newKey] = provider;
    },
    upsertMcpServer: (state, action: PayloadAction<{ oldName?: string; server: McpServerConfig }>) => {
      if (!state.config) return;
      const { oldName, server } = action.payload;
      const servers = state.config.mcp.servers;
      const idx = oldName
        ? servers.findIndex((s) => s.name === oldName)
        : servers.findIndex((s) => s.name === server.name);
      if (idx >= 0) {
        servers[idx] = { ...server };
      } else {
        servers.push({ ...server });
      }
    },
    deleteMcpServer: (state, action: PayloadAction<string>) => {
      if (!state.config) return;
      state.config.mcp.servers = state.config.mcp.servers.filter((s) => s.name !== action.payload);
    },
    toggleMcpServer: (state, action: PayloadAction<string>) => {
      if (!state.config) return;
      const server = state.config.mcp.servers.find((s) => s.name === action.payload);
      if (server) {
        server.enabled = server.enabled === false ? true : false;
      }
    },
  },
  extraReducers: (builder) => {
    builder
      .addCase(fetchProviderPresets.fulfilled, (state, action) => {
        state.providerPresets = action.payload;
      })
      .addCase(fetchModelCapabilities.fulfilled, (state, action) => {
        state.modelCapabilities = action.payload;
      })
      .addCase(fetchConfig.pending, (state) => {
        state.loading = true;
        state.error = null;
      })
      .addCase(fetchConfig.fulfilled, (state, action) => {
        state.loading = false;
        state.config = action.payload;
      })
      .addCase(fetchConfig.rejected, (state, action) => {
        state.loading = false;
        state.error = action.payload as string;
      })
      .addCase(saveConfig.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(saveConfig.fulfilled, (state, action) => {
        state.saving = false;
        state.config = action.payload;
      })
      .addCase(saveConfig.rejected, (state, action) => {
        state.saving = false;
        state.error = action.payload as string;
      })
      .addCase(switchModel.fulfilled, (state, action) => {
        state.config = action.payload;
      })
      .addCase(updateModelSettings.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(updateModelSettings.fulfilled, (state, action) => {
        state.saving = false;
        state.config = action.payload;
      })
      .addCase(updateModelSettings.rejected, (state, action) => {
        state.saving = false;
        state.error = action.payload as string;
      })
      .addCase(setPermissionLevel.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(setPermissionLevel.fulfilled, (state, action) => {
        state.saving = false;
        state.config = action.payload;
      })
      .addCase(setPermissionLevel.rejected, (state, action) => {
        state.saving = false;
        state.error = action.payload as string;
      });
  },
});

export const { setAppearance, setThemePreset, setFontPreset, setFontSize, setAgentTrace, openSettings, closeSettings, openOnboarding, closeOnboarding, dismissOnboarding, setActiveTab, upsertProvider, deleteProvider, setDefaultModel, updateProvider, upsertMcpServer, deleteMcpServer, toggleMcpServer } = settingsSlice.actions;
export default settingsSlice.reducer;
