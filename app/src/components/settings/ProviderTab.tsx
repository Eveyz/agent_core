import { useState, useEffect, useCallback, useMemo, useRef, useId } from 'react';
import { useSelector } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { RootState } from '../../store';
import {
  upsertProvider,
  deleteProvider,
  updateProvider,
  setDefaultModel,
  switchModel,
  fetchProviderPresets,
  updateModelSettings,
  type ApiMode,
  type ConnectionTestResponse,
  type DiscoveredModel,
  type DiscoverModelsResponse,
  type ProviderConfig,
  type ProviderModelEntry,
  type ProviderPresetInfo,
} from '../../features/settings/settingsSlice';
import { useConfirmDialog } from '../ui/DialogManager';
import {
  FALLBACK_EFFORT_LEVELS,
  formatEffortLabel,
  resolveEffectiveCapabilities,
  resolveSupportsImages,
} from '../../utils/modelCapabilities';
import { shortModelLabel } from '../agents/agentIdentity';
import ServerIcon from 'lucide-react/dist/esm/icons/server.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import PencilIcon from 'lucide-react/dist/esm/icons/pencil.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash.mjs';
import StarIcon from 'lucide-react/dist/esm/icons/star.mjs';
import SaveIcon from 'lucide-react/dist/esm/icons/save.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import EyeIcon from 'lucide-react/dist/esm/icons/eye.mjs';
import EyeOffIcon from 'lucide-react/dist/esm/icons/eye-off.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import GlobeIcon from 'lucide-react/dist/esm/icons/globe.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import PlugIcon from 'lucide-react/dist/esm/icons/plug.mjs';
import SparklesIcon from 'lucide-react/dist/esm/icons/sparkles.mjs';
import ExternalLinkIcon from 'lucide-react/dist/esm/icons/external-link.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import SlidersIcon from 'lucide-react/dist/esm/icons/sliders.mjs';

interface ModelRow {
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

interface ProviderFormData {
  provider_key: string;
  provider_name: string;
  preset_id?: string;
  api_mode?: ApiMode;
  base_url: string;
  api_key: string;
  models: ModelRow[];
}

const EMPTY_FORM: ProviderFormData = {
  provider_key: '',
  provider_name: '',
  preset_id: 'custom',
  api_mode: undefined,
  base_url: '',
  api_key: '',
  models: [{ key: '', model_id: '' }],
};

type ModelFilterMode = 'chat' | 'thinking' | 'vision' | 'all';

type RightPaneView =
  | { kind: 'detail' }
  | { kind: 'catalog' }
  | { kind: 'quick-connect'; preset: ProviderPresetInfo }
  | { kind: 'edit-form'; editKey: string | null; appendBlankModel: boolean };

function extractHost(url?: string): string {
  if (!url) return 'No endpoint';
  try {
    return new URL(url).host;
  } catch {
    return url.replace(/^https?:\/\//, '').split('/')[0] || url;
  }
}

function providerMonogram(name: string): string {
  const cleaned = name.trim();
  if (!cleaned) return 'P';
  const parts = cleaned.split(/[\s_\-./]+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0] ?? ''}${parts[1][0] ?? ''}`.toUpperCase();
  }
  return cleaned.slice(0, 2).toUpperCase();
}

function formatTokenCount(tokens?: number | null): string | null {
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

function uniqueProviderKey(base: string, existing: Record<string, ProviderConfig>): string {
  const clean = base.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, '-') || 'custom';
  if (!existing[clean]) return clean;
  let i = 2;
  while (existing[`${clean}-${i}`]) i += 1;
  return `${clean}-${i}`;
}

function matchPresetForProvider(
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
    presets.find((p) => p.host_patterns.some((pat) => urlLower.includes(pat.toLowerCase()))) ??
    null
  );
}

function discoveredModelToEntry(model: DiscoveredModel): ProviderModelEntry {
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

function modelRowToEntry(row: ModelRow): ProviderModelEntry {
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
    effort_levels: row.effort_levels && row.effort_levels.length > 0 ? row.effort_levels : undefined,
    api_mode: row.api_mode,
    prompt_cache_ttl: row.prompt_cache_ttl,
  };
}

function sourceBadgeLabel(source: DiscoveredModel['source']): string | null {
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

function categoryHeading(cat: ProviderPresetInfo['category']): string {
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

// ── Reusable Discovered Model Picker ─────────────────────────────────

function DiscoveredModelPicker({
  models,
  selectedIds,
  existingIds,
  onToggleId,
  onSelectMany,
  filter,
  onFilterChange,
  query,
  onQueryChange,
}: {
  models: DiscoveredModel[];
  selectedIds: Set<string>;
  existingIds?: Set<string>;
  onToggleId: (modelId: string) => void;
  onSelectMany?: (modelIds: string[], select: boolean) => void;
  filter: ModelFilterMode;
  onFilterChange: (f: ModelFilterMode) => void;
  query: string;
  onQueryChange: (q: string) => void;
}) {
  const searchId = useId();
  const q = query.trim().toLowerCase();

  const { primaryList, nonChatList } = useMemo(() => {
    const matchesQuery = (m: DiscoveredModel) =>
      !q ||
      m.model_id.toLowerCase().includes(q) ||
      m.display_name.toLowerCase().includes(q) ||
      m.suggested_key.toLowerCase().includes(q);

    const matchesFilter = (m: DiscoveredModel) => {
      if (filter === 'thinking') return m.supports_thinking;
      if (filter === 'vision') return m.supports_images;
      return true;
    };

    const primary: DiscoveredModel[] = [];
    const nonChat: DiscoveredModel[] = [];
    for (const m of models) {
      if (!matchesQuery(m) || !matchesFilter(m)) continue;
      if (filter === 'all' || m.is_chat_model) {
        primary.push(m);
      } else {
        nonChat.push(m);
      }
    }
    return { primaryList: primary, nonChatList: nonChat };
  }, [filter, models, q]);

  const filterTabs: Array<{ id: ModelFilterMode; label: string }> = [
    { id: 'chat', label: 'Chat' },
    { id: 'thinking', label: 'Thinking' },
    { id: 'vision', label: 'Vision' },
    { id: 'all', label: 'All' },
  ];

  const renderRow = (m: DiscoveredModel) => {
    const checked = selectedIds.has(m.model_id);
    const alreadyAdded = existingIds?.has(m.model_id) ?? false;
    const ctx = formatTokenCount(m.context_tokens);
    const out = formatTokenCount(m.max_output_tokens);
    const srcLabel = sourceBadgeLabel(m.source);

    return (
      <label
        key={m.model_id}
        className={`provider-discover-row${checked ? ' is-checked' : ''}`}
      >
        <input
          type="checkbox"
          checked={checked}
          onChange={() => onToggleId(m.model_id)}
        />
        <span className="provider-discover-main">
          <span className="provider-discover-title-row">
            <span className="provider-discover-name">{m.display_name || m.suggested_key}</span>
            {m.recommended && <span className="provider-tag-accent">Recommended</span>}
            {alreadyAdded && <span className="provider-tag-muted">Added</span>}
          </span>
          <span className="provider-discover-id">{m.model_id}</span>
        </span>
        <span className="provider-discover-specs">
          {(ctx || out) && (
            <span className="provider-model-limits">
              {[ctx ? `${ctx} ctx` : null, out ? `${out} out` : null].filter(Boolean).join(' · ')}
            </span>
          )}
          <span className="provider-model-caps">
            {m.supports_thinking && (
              <span className="provider-cap-chip">
                {m.effort_levels.length > 0
                  ? `Think (${m.effort_levels.length})`
                  : 'Thinking'}
              </span>
            )}
            {m.supports_images && <span className="provider-cap-chip">Vision</span>}
            {srcLabel && <span className="provider-cap-chip is-source">{srcLabel}</span>}
          </span>
        </span>
      </label>
    );
  };

  return (
    <div className="provider-discover-box">
      <div className="provider-discover-toolbar">
        <search className="provider-discover-search">
          <label htmlFor={searchId} className="visually-hidden">
            Filter fetched models
          </label>
          <SearchIcon size={13} className="provider-rail-search-icon" aria-hidden="true" />
          <input
            id={searchId}
            type="search"
            className="provider-rail-search-input"
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            placeholder={`Search ${models.length} models…`}
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
          />
        </search>

        <div className="provider-filter-pills" role="group" aria-label="Filter models by capability">
          {filterTabs.map((tab) => (
            <button
              key={tab.id}
              type="button"
              className={`provider-filter-pill${filter === tab.id ? ' active' : ''}`}
              aria-pressed={filter === tab.id}
              onClick={() => onFilterChange(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </div>

        {onSelectMany && primaryList.length > 0 && primaryList.length <= 20 && (
          <button
            type="button"
            className="provider-inline-add-btn"
            onClick={() => {
              const allSelected = primaryList.every((m) => selectedIds.has(m.model_id));
              onSelectMany(
                primaryList.map((m) => m.model_id),
                !allSelected,
              );
            }}
          >
            {primaryList.every((m) => selectedIds.has(m.model_id)) ? 'Clear shown' : 'Select shown'}
          </button>
        )}
      </div>

      <div className="provider-discover-list">
        {primaryList.length === 0 ? (
          <div className="provider-discover-empty">No models match this filter.</div>
        ) : (
          primaryList.map(renderRow)
        )}

        {nonChatList.length > 0 && (
          <details className="provider-discover-other">
            <summary>Other non-chat models ({nonChatList.length})</summary>
            <div className="provider-discover-other-list">{nonChatList.map(renderRow)}</div>
          </details>
        )}
      </div>
    </div>
  );
}

// ── Quick Connect Flow for Known Providers ───────────────────────────

function QuickConnectView({
  preset,
  existingProviders,
  onSaved,
  onCancel,
}: {
  preset: ProviderPresetInfo;
  existingProviders: Record<string, ProviderConfig>;
  onSaved: (savedKey: string) => void;
  onCancel: () => void;
}) {
  const dispatch = useAppDispatch();
  const formId = useId();
  const [providerKey, setProviderKey] = useState(() =>
    uniqueProviderKey(preset.id, existingProviders),
  );
  const [regionId, setRegionId] = useState(preset.regional_urls[0]?.id ?? '');
  const [baseUrl, setBaseUrl] = useState(
    preset.regional_urls[0]?.base_url ?? preset.default_base_url,
  );
  const [apiMode, setApiMode] = useState<ApiMode | ''>(
    preset.default_api_mode === 'anthropic_messages' ? 'anthropic_messages' : '',
  );
  const [apiKey, setApiKey] = useState(preset.requires_api_key ? '' : 'ollama');
  const [showKey, setShowKey] = useState(false);

  const [fetching, setFetching] = useState(false);
  const [discovery, setDiscovery] = useState<DiscoverModelsResponse | null>(null);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [manualModelId, setManualModelId] = useState('');
  const [manualModels, setManualModels] = useState<string[]>([]);
  const [filter, setFilter] = useState<ModelFilterMode>('chat');
  const [searchQuery, setSearchQuery] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [makeDefault, setMakeDefault] = useState(false);

  // Reset when preset changes
  useEffect(() => {
    setProviderKey(uniqueProviderKey(preset.id, existingProviders));
    const firstRegion = preset.regional_urls[0];
    setRegionId(firstRegion?.id ?? '');
    setBaseUrl(firstRegion?.base_url ?? preset.default_base_url);
    setApiMode(preset.default_api_mode === 'anthropic_messages' ? 'anthropic_messages' : '');
    setApiKey(preset.requires_api_key ? '' : preset.id);
    setShowKey(false);
    setDiscovery(null);
    setFetchError(null);
    setSelectedIds(new Set());
    setManualModels([]);
    setManualModelId('');
    setSubmitError(null);
  }, [preset, existingProviders]);

  const runDiscovery = useCallback(
    async (refreshCatalog = false) => {
      if (preset.requires_api_key && !apiKey.trim()) {
        setFetchError('Enter your API key first to fetch available models.');
        return;
      }
      setFetching(true);
      setFetchError(null);
      setSubmitError(null);
      try {
        const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
          request: {
            base_url: baseUrl.trim(),
            api_key: apiKey.trim(),
            preset_id: preset.id,
            api_mode: apiMode || undefined,
            refresh_catalog: refreshCatalog,
          },
        });
        setDiscovery(res);
        // Pre-select recommended models (up to 4), or top 3 chat models if none marked recommended.
        const recommended = res.models.filter((m) => m.recommended && m.is_chat_model).slice(0, 4);
        const fallback =
          recommended.length > 0
            ? recommended
            : res.models.filter((m) => m.is_chat_model).slice(0, 3);
        setSelectedIds(new Set(fallback.map((m) => m.model_id)));
      } catch (err) {
        setFetchError(String(err));
      } finally {
        setFetching(false);
      }
    },
    [apiKey, apiMode, baseUrl, preset.id, preset.requires_api_key],
  );

  // Local providers (Ollama / LM Studio) require no key — auto-scan on open.
  useEffect(() => {
    if (!preset.requires_api_key) {
      void runDiscovery(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preset.id]);

  const handleRegionSelect = (id: string, url: string) => {
    setRegionId(id);
    setBaseUrl(url);
  };

  const toggleModelId = (modelId: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(modelId)) next.delete(modelId);
      else next.add(modelId);
      return next;
    });
    setSubmitError(null);
  };

  const handleSelectMany = (ids: string[], select: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      for (const id of ids) {
        if (select) next.add(id);
        else next.delete(id);
      }
      return next;
    });
  };

  const addManualModel = () => {
    const trimmed = manualModelId.trim();
    if (!trimmed) return;
    if (!manualModels.includes(trimmed)) {
      setManualModels((prev) => [...prev, trimmed]);
    }
    setManualModelId('');
    setSubmitError(null);
  };

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const keyTrimmed = providerKey.trim();
    if (!keyTrimmed) {
      setSubmitError('Provider key is required.');
      return;
    }
    if (existingProviders[keyTrimmed]) {
      setSubmitError(`Provider key "${keyTrimmed}" already exists — change it in Advanced.`);
      return;
    }
    if (preset.requires_api_key && !apiKey.trim()) {
      setSubmitError('API key is required.');
      return;
    }

    const modelsMap: Record<string, ProviderModelEntry> = {};
    const discoveredById = new Map((discovery?.models ?? []).map((m) => [m.model_id, m]));

    // Selected live-discovered models
    for (const modelId of selectedIds) {
      const dm = discoveredById.get(modelId);
      if (!dm) continue;
      let entryKey = dm.suggested_key || modelId;
      if (modelsMap[entryKey]) {
        entryKey = modelId;
      }
      modelsMap[entryKey] = discoveredModelToEntry(dm);
    }

    // Any manually added model IDs
    for (const rawId of manualModels) {
      const key = shortModelLabel(rawId) || rawId;
      if (!modelsMap[key]) {
        modelsMap[key] = {
          model_id: rawId,
          supports_images: resolveSupportsImages(rawId),
        };
      }
    }

    // If user didn't fetch yet and didn't add manual models, fall back to preset's recommended starter models
    if (Object.keys(modelsMap).length === 0 && preset.recommended_models.length > 0) {
      for (const rec of preset.recommended_models.slice(0, 3)) {
        modelsMap[rec.key] = {
          model_id: rec.model_id,
          display_name: rec.label,
          supports_images: resolveSupportsImages(rec.model_id),
        };
      }
    }

    if (Object.keys(modelsMap).length === 0) {
      setSubmitError('Fetch and select at least one model, or enter a model ID manually.');
      return;
    }

    const providerData: ProviderConfig = {
      name: preset.display_name,
      preset_id: preset.id,
      api_mode: apiMode || undefined,
      base_url: baseUrl.trim(),
      api_key: apiKey.trim() || preset.id,
      max_context_tokens: 128000,
      react_enabled: true,
      max_iterations: 100,
      request_timeout_secs: 1800,
      models: modelsMap,
    };

    const firstModel = Object.keys(modelsMap)[0];
    if (makeDefault && firstModel) {
      dispatch(setDefaultModel(`${keyTrimmed}/${firstModel}`));
    }
    dispatch(upsertProvider({ key: keyTrimmed, provider: providerData }));
    onSaved(keyTrimmed);
  };

  const totalChosen = selectedIds.size + manualModels.length;

  return (
    <form
      className="provider-editor-form"
      onSubmit={handleSubmit}
      aria-labelledby={`${formId}-title`}
      noValidate
    >
      <div className="provider-editor-header">
        <button type="button" className="provider-back-btn" onClick={onCancel}>
          <ArrowLeftIcon size={14} />
          <span>Back</span>
        </button>
        <span className="provider-rail-monogram is-default" aria-hidden="true">
          {providerMonogram(preset.display_name)}
        </span>
        <div className="provider-quick-heading">
          <h4 id={`${formId}-title`} className="provider-editor-title">
            Connect {preset.display_name}
          </h4>
          <span className="provider-quick-desc">{preset.description}</span>
        </div>
      </div>

      {/* Region endpoint picker when preset has multiple regions */}
      {preset.regional_urls.length > 1 && (
        <fieldset className="provider-region-fieldset">
          <legend className="model-form-label">Endpoint Region</legend>
          <div className="settings-segmented">
            {preset.regional_urls.map((reg) => {
              const active = regionId === reg.id;
              return (
                <button
                  key={reg.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  className={`settings-segmented-btn${active ? ' active' : ''}`}
                  onClick={() => handleRegionSelect(reg.id, reg.base_url)}
                >
                  {reg.label}
                </button>
              );
            })}
          </div>
        </fieldset>
      )}

      {/* Primary credential field — literally all most users need */}
      {preset.requires_api_key ? (
        <div className="model-form-field">
          <div className="provider-label-row">
            <label className="model-form-label" htmlFor={`${formId}-apikey`}>
              API Key <span className="required" aria-hidden="true">*</span>
            </label>
            {preset.key_url && (
              <a
                href={preset.key_url}
                target="_blank"
                rel="noreferrer"
                className="provider-doc-link"
              >
                Get API key <ExternalLinkIcon size={11} aria-hidden="true" />
              </a>
            )}
          </div>
          <div className="provider-key-fetch-row">
            <div className="provider-secret-input-wrap" style={{ flex: 1 }}>
              <input
                id={`${formId}-apikey`}
                name="api_key"
                type={showKey ? 'text' : 'password'}
                className="settings-input provider-secret-input"
                value={apiKey}
                onChange={(e) => {
                  setApiKey(e.target.value);
                  setFetchError(null);
                  setSubmitError(null);
                }}
                placeholder={
                  preset.env_var_hint ? `Paste key or \${${preset.env_var_hint}}` : 'sk-...'
                }
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                required
                aria-invalid={Boolean(fetchError || submitError)}
              />
              <button
                type="button"
                className="provider-secret-toggle"
                aria-pressed={showKey}
                aria-label={showKey ? 'Hide API key' : 'Show API key'}
                onClick={() => setShowKey((v) => !v)}
              >
                {showKey ? <EyeOffIcon size={14} /> : <EyeIcon size={14} />}
              </button>
            </div>
            <button
              type="button"
              className="provider-fetch-btn"
              onClick={() => void runDiscovery(false)}
              disabled={fetching}
            >
              {fetching ? (
                <LoaderIcon size={13} className="settings-spinner" aria-hidden="true" />
              ) : (
                <RefreshCwIcon size={13} aria-hidden="true" />
              )}
              <span>{fetching ? 'Fetching…' : 'Fetch Models'}</span>
            </button>
          </div>
          {preset.env_var_hint && (
            <span className="provider-field-hint">
              Tip: You can also reference an environment variable such as{' '}
              <code>{`\${${preset.env_var_hint}}`}</code>.
            </span>
          )}
        </div>
      ) : (
        <div className="provider-local-banner">
          <div className="provider-local-banner-text">
            <strong>Local server</strong> — no API key required. Endpoint: <code>{baseUrl}</code>
          </div>
          <button
            type="button"
            className="provider-fetch-btn"
            onClick={() => void runDiscovery(false)}
            disabled={fetching}
          >
            {fetching ? (
              <LoaderIcon size={13} className="settings-spinner" aria-hidden="true" />
            ) : (
              <RefreshCwIcon size={13} aria-hidden="true" />
            )}
            <span>{fetching ? 'Scanning…' : 'Scan Local Models'}</span>
          </button>
        </div>
      )}

      {/* Status feedback */}
      {fetchError && (
        <div className="provider-status-banner is-error" role="alert">
          <AlertCircleIcon size={14} aria-hidden="true" />
          <span>{fetchError}</span>
        </div>
      )}
      {discovery && (
        <div className="provider-status-banner is-ok" role="status" aria-live="polite">
          <CheckCircleIcon size={14} aria-hidden="true" />
          <span>
            Found {discovery.models.length} models in {discovery.latency_ms}ms
            {discovery.catalog_used ? ' · specs enriched from catalog' : ''}
            {discovery.warning ? ` — ${discovery.warning}` : ''}
          </span>
        </div>
      )}

      {/* Discovered models picker */}
      {discovery && discovery.models.length > 0 && (
        <div className="provider-quick-models-block">
          <div className="provider-editor-models-head">
            <h5 className="models-section-title">
              Available Models ({selectedIds.size} selected)
            </h5>
            <button
              type="button"
              className="provider-inline-add-btn"
              onClick={() => void runDiscovery(true)}
              disabled={fetching}
              title="Refresh models and public spec catalog"
            >
              <RefreshCwIcon size={12} /> Refresh specs
            </button>
          </div>
          <DiscoveredModelPicker
            models={discovery.models}
            selectedIds={selectedIds}
            onToggleId={toggleModelId}
            onSelectMany={handleSelectMany}
            filter={filter}
            onFilterChange={setFilter}
            query={searchQuery}
            onQueryChange={setSearchQuery}
          />
        </div>
      )}

      {/* Manual model ID escape hatch (e.g. Volcengine ep-* endpoints or brand-new models) */}
      <details className="provider-conn-details">
        <summary className="provider-conn-summary">
          <ChevronRightIcon size={13} className="provider-conn-chevron" aria-hidden="true" />
          <SlidersIcon size={12} className="provider-conn-icon" aria-hidden="true" />
          <span className="provider-conn-summary-text">
            Advanced (Key, Base URL, Protocol, Manual Model ID)
          </span>
          <span className="provider-conn-summary-host">{baseUrl}</span>
        </summary>
        <div className="provider-conn-body">
          <div className="provider-form-row-2">
            <div className="model-form-field">
              <label className="model-form-label" htmlFor={`${formId}-pkey`}>
                Provider Key
              </label>
              <input
                id={`${formId}-pkey`}
                className="settings-input"
                value={providerKey}
                onChange={(e) => setProviderKey(e.target.value)}
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
              />
            </div>
            <div className="model-form-field">
              <label className="model-form-label" htmlFor={`${formId}-apimode`}>
                API Protocol
              </label>
              <select
                id={`${formId}-apimode`}
                className="settings-input"
                value={apiMode}
                onChange={(e) => setApiMode((e.target.value as ApiMode) || '')}
              >
                <option value="">Auto (Recommended)</option>
                <option value="chat_completions">OpenAI Chat Completions</option>
                <option value="responses">OpenAI Responses API</option>
                <option value="anthropic_messages">Anthropic Messages</option>
              </select>
            </div>
          </div>

          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-baseurl`}>
              Base URL
            </label>
            <input
              id={`${formId}-baseurl`}
              type="url"
              className="settings-input"
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
            />
          </div>

          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-manual`}>
              Add Model ID Manually
            </label>
            <div className="provider-key-fetch-row">
              <input
                id={`${formId}-manual`}
                className="settings-input"
                style={{ flex: 1 }}
                value={manualModelId}
                onChange={(e) => setManualModelId(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    addManualModel();
                  }
                }}
                placeholder="e.g. ep-2026xxxx or custom/model-id"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
              />
              <button type="button" className="provider-action-pill" onClick={addManualModel}>
                <PlusIcon size={12} /> Add
              </button>
            </div>
            {manualModels.length > 0 && (
              <div className="provider-manual-chips">
                {manualModels.map((id) => (
                  <span key={id} className="provider-manual-chip">
                    <code>{id}</code>
                    <button
                      type="button"
                      aria-label={`Remove ${id}`}
                      onClick={() => setManualModels((prev) => prev.filter((x) => x !== id))}
                    >
                      <XIcon size={11} />
                    </button>
                  </span>
                ))}
              </div>
            )}
          </div>
        </div>
      </details>

      {submitError && (
        <div className="provider-status-banner is-error" role="alert">
          <AlertCircleIcon size={14} aria-hidden="true" />
          <span>{submitError}</span>
        </div>
      )}

      <div className="model-form-actions provider-editor-actions provider-quick-footer">
        <label className="provider-check-label">
          <input
            type="checkbox"
            checked={makeDefault}
            onChange={(e) => setMakeDefault(e.target.checked)}
          />
          <span>Switch to first model after saving</span>
        </label>
        <div style={{ display: 'flex', gap: 8 }}>
          <button type="button" className="btn-secondary" onClick={onCancel}>
            <XIcon size={14} /> Cancel
          </button>
          <button type="submit" className="btn-primary">
            <SaveIcon size={14} />{' '}
            {totalChosen > 0
              ? `Connect (${totalChosen} model${totalChosen > 1 ? 's' : ''})`
              : `Connect ${preset.display_name}`}
          </button>
        </div>
      </div>
    </form>
  );
}

// ── Custom / Full Provider Editor Form ───────────────────────────────

function ProviderForm({
  editKey,
  appendBlankModel,
  onSaved,
  onCancel,
}: {
  editKey: string | null;
  appendBlankModel?: boolean;
  onSaved: (savedKey: string) => void;
  onCancel: () => void;
}) {
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const [form, setForm] = useState<ProviderFormData>(EMPTY_FORM);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [showApiKey, setShowApiKey] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [fetchMsg, setFetchMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const formId = useId();
  const formRef = useRef<HTMLFormElement>(null);

  useEffect(() => {
    setShowApiKey(false);
    setErrors({});
    setFetchMsg(null);
    if (editKey && config?.providers[editKey]) {
      const provider = config.providers[editKey];
      const existingModels: ModelRow[] = Object.entries(provider.models).map(([k, m]) => ({
        key: k,
        model_id: m.model_id,
        display_name: m.display_name,
        temperature: m.temperature,
        max_context_tokens: m.max_context_tokens,
        max_tokens: m.max_tokens,
        system_prompt: m.system_prompt,
        reasoning_effort: m.reasoning_effort,
        thinking_enabled: m.thinking_enabled,
        supports_images: resolveSupportsImages(m.model_id, m.supports_images),
        supports_thinking: m.supports_thinking,
        effort_levels: m.effort_levels,
        api_mode: m.api_mode,
        prompt_cache_ttl: m.prompt_cache_ttl,
      }));
      if (appendBlankModel || existingModels.length === 0) {
        existingModels.push({ key: '', model_id: '' });
      }
      setForm({
        provider_key: editKey,
        provider_name: provider.name ?? '',
        preset_id: provider.preset_id,
        api_mode: provider.api_mode,
        base_url: provider.base_url,
        api_key: provider.api_key,
        models: existingModels,
      });
    } else {
      setForm(EMPTY_FORM);
    }
  }, [editKey, appendBlankModel, config]);

  const updateField = useCallback(
    <K extends keyof ProviderFormData>(field: K, value: ProviderFormData[K]) => {
      setForm((prev) => ({ ...prev, [field]: value }));
      setErrors((prev) => {
        if (!prev[field]) return prev;
        const next = { ...prev };
        delete next[field];
        return next;
      });
    },
    [],
  );

  const updateModelRow = (index: number, patch: Partial<ModelRow>) => {
    setForm((prev) => ({
      ...prev,
      models: prev.models.map((row, i) => {
        if (i !== index) return row;
        const next = { ...row, ...patch };
        if (patch.model_id !== undefined && patch.supports_images === undefined) {
          next.supports_images = resolveSupportsImages(patch.model_id);
        }
        return next;
      }),
    }));
    setErrors((prev) => {
      if (!prev[`model_${index}`] && !prev[`model_${index}_id`]) return prev;
      const next = { ...prev };
      delete next[`model_${index}`];
      delete next[`model_${index}_id`];
      return next;
    });
  };

  const addModelRow = () => {
    setForm((prev) => ({
      ...prev,
      models: [...prev.models, { key: '', model_id: '' }],
    }));
  };

  const removeModelRow = (index: number) => {
    setForm((prev) => ({
      ...prev,
      models: prev.models.filter((_, i) => i !== index),
    }));
  };

  const handleFetchIntoCustomForm = async () => {
    if (!form.base_url.trim()) {
      setFetchMsg({ ok: false, text: 'Enter Base URL before fetching models.' });
      return;
    }
    setFetching(true);
    setFetchMsg(null);
    try {
      const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
        request: {
          base_url: form.base_url.trim(),
          api_key: form.api_key.trim(),
          preset_id: form.preset_id,
          api_mode: form.api_mode,
          refresh_catalog: false,
        },
      });
      const chatModels = res.models.filter((m) => m.is_chat_model);
      if (chatModels.length === 0) {
        setFetchMsg({ ok: false, text: 'Endpoint responded but returned 0 chat models.' });
        return;
      }
      setForm((prev) => {
        const existing = prev.models.filter((m) => m.model_id.trim().length > 0);
        const existingIds = new Set(existing.map((m) => m.model_id));
        const additions: ModelRow[] = [];
        for (const dm of chatModels.slice(0, 12)) {
          if (existingIds.has(dm.model_id)) continue;
          const entry = discoveredModelToEntry(dm);
          additions.push({
            key: dm.suggested_key || dm.model_id,
            ...entry,
          });
        }
        const merged = [...existing, ...additions];
        return {
          ...prev,
          models: merged.length > 0 ? merged : [{ key: '', model_id: '' }],
        };
      });
      setFetchMsg({
        ok: true,
        text: `Fetched ${chatModels.length} chat model(s) in ${res.latency_ms}ms.`,
      });
    } catch (err) {
      setFetchMsg({ ok: false, text: String(err) });
    } finally {
      setFetching(false);
    }
  };

  const validate = (): Record<string, string> => {
    const next: Record<string, string> = {};
    if (!form.provider_key.trim()) next.provider_key = 'Provider key is required';
    if (!form.base_url.trim()) next.base_url = 'Base URL is required';
    if (!form.api_key.trim() && !form.base_url.includes('localhost') && !form.base_url.includes('127.0.0.1')) {
      next.api_key = 'API Key is required';
    }

    if (config) {
      const isNewProvider = !editKey || editKey !== form.provider_key.trim();
      if (isNewProvider && config.providers[form.provider_key.trim()]) {
        next.provider_key = 'A provider with this key already exists';
      }
    }

    form.models.forEach((row, i) => {
      if (!row.key.trim()) next[`model_${i}`] = 'Model key is required';
      if (!row.model_id.trim()) next[`model_${i}_id`] = 'Model ID is required';
    });

    const keys = form.models.map((r) => r.key.trim()).filter(Boolean);
    const dupes = keys.filter((item, idx) => keys.indexOf(item) !== idx);
    if (dupes.length > 0) {
      form.models.forEach((row, i) => {
        if (dupes.includes(row.key.trim())) {
          next[`model_${i}`] = 'Duplicate model key in this provider';
        }
      });
    }

    setErrors(next);
    return next;
  };

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const nextErrors = validate();
    const firstErrorKey = Object.keys(nextErrors)[0];
    if (firstErrorKey) {
      const target = formRef.current?.querySelector<HTMLElement>(
        `[data-field="${firstErrorKey}"]`,
      );
      target?.focus();
      return;
    }

    const trimmedKey = form.provider_key.trim();
    const models: Record<string, ProviderModelEntry> = {};
    form.models.forEach((row) => {
      if (row.key.trim()) {
        models[row.key.trim()] = modelRowToEntry(row);
      }
    });

    const existingProvider = editKey && config ? config.providers[editKey] : null;
    const providerData: ProviderConfig = {
      name: form.provider_name.trim() || trimmedKey,
      preset_id: form.preset_id ?? existingProvider?.preset_id,
      api_mode: form.api_mode,
      base_url: form.base_url.trim(),
      api_key: form.api_key.trim(),
      max_context_tokens: existingProvider?.max_context_tokens ?? 128000,
      temperature: existingProvider?.temperature,
      max_tokens: existingProvider?.max_tokens,
      react_enabled: existingProvider?.react_enabled ?? true,
      system_prompt: existingProvider?.system_prompt,
      max_iterations: existingProvider?.max_iterations ?? 100,
      request_timeout_secs: existingProvider?.request_timeout_secs ?? 1800,
      models,
    };

    if (editKey && config) {
      dispatch(
        updateProvider({
          oldKey: editKey,
          newKey: trimmedKey,
          provider: providerData,
        }),
      );
    } else {
      dispatch(
        upsertProvider({
          key: trimmedKey,
          provider: providerData,
        }),
      );
    }

    onSaved(trimmedKey);
  };

  const inputClass = (field: string) =>
    `settings-input ${errors[field] ? 'settings-input-error' : ''}`;

  const headingId = `${formId}-heading`;

  return (
    <form
      ref={formRef}
      className="provider-editor-form"
      onSubmit={handleSubmit}
      aria-labelledby={headingId}
      noValidate
    >
      <div className="provider-editor-header">
        <button type="button" className="provider-back-btn" onClick={onCancel}>
          <ArrowLeftIcon size={14} />
          <span>Back</span>
        </button>
        <h4 id={headingId} className="provider-editor-title">
          {editKey ? `Edit ${editKey}` : 'Add Custom Provider'}
        </h4>
      </div>

      <div className="provider-editor-fields">
        <div className="provider-form-row-2">
          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-key`}>
              Provider Key <span className="required" aria-hidden="true">*</span>
            </label>
            <input
              id={`${formId}-key`}
              name="provider_key"
              data-field="provider_key"
              className={inputClass('provider_key')}
              value={form.provider_key}
              onChange={(e) => updateField('provider_key', e.target.value)}
              placeholder="e.g. my-gateway, vllm"
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
              required
              aria-invalid={Boolean(errors.provider_key)}
              aria-describedby={errors.provider_key ? `${formId}-key-err` : undefined}
            />
            {errors.provider_key && (
              <span id={`${formId}-key-err`} className="field-error" role="alert">
                {errors.provider_key}
              </span>
            )}
          </div>

          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-apikey`}>
              API Key <span className="required" aria-hidden="true">*</span>
            </label>
            <div className="provider-secret-input-wrap">
              <input
                id={`${formId}-apikey`}
                name="api_key"
                data-field="api_key"
                className={`${inputClass('api_key')} provider-secret-input`}
                type={showApiKey ? 'text' : 'password'}
                value={form.api_key}
                onChange={(e) => updateField('api_key', e.target.value)}
                placeholder="sk-... or ${ENV_VAR}"
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                required
                aria-invalid={Boolean(errors.api_key)}
                aria-describedby={errors.api_key ? `${formId}-apikey-err` : undefined}
              />
              <button
                type="button"
                className="provider-secret-toggle"
                aria-pressed={showApiKey}
                aria-label={showApiKey ? 'Hide API key' : 'Show API key'}
                onClick={() => setShowApiKey((v) => !v)}
              >
                {showApiKey ? <EyeOffIcon size={14} /> : <EyeIcon size={14} />}
              </button>
            </div>
            {errors.api_key && (
              <span id={`${formId}-apikey-err`} className="field-error" role="alert">
                {errors.api_key}
              </span>
            )}
          </div>
        </div>

        <div className="provider-form-row-2">
          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-url`}>
              Base URL <span className="required" aria-hidden="true">*</span>
            </label>
            <input
              id={`${formId}-url`}
              name="base_url"
              type="url"
              data-field="base_url"
              className={inputClass('base_url')}
              value={form.base_url}
              onChange={(e) => updateField('base_url', e.target.value)}
              placeholder="https://api.example.com/v1"
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
              required
              aria-invalid={Boolean(errors.base_url)}
              aria-describedby={errors.base_url ? `${formId}-url-err` : undefined}
            />
            {errors.base_url && (
              <span id={`${formId}-url-err`} className="field-error" role="alert">
                {errors.base_url}
              </span>
            )}
          </div>

          <div className="model-form-field">
            <label className="model-form-label" htmlFor={`${formId}-protocol`}>
              API Protocol
            </label>
            <select
              id={`${formId}-protocol`}
              className="settings-input"
              value={form.api_mode ?? ''}
              onChange={(e) =>
                updateField('api_mode', (e.target.value as ApiMode) || undefined)
              }
            >
              <option value="">Auto-detect</option>
              <option value="chat_completions">OpenAI Chat Completions</option>
              <option value="responses">OpenAI Responses API</option>
              <option value="anthropic_messages">Anthropic Messages</option>
            </select>
          </div>
        </div>
      </div>

      {fetchMsg && (
        <div
          className={`provider-status-banner ${fetchMsg.ok ? 'is-ok' : 'is-error'}`}
          role="status"
          aria-live="polite"
        >
          {fetchMsg.ok ? (
            <CheckCircleIcon size={14} aria-hidden="true" />
          ) : (
            <AlertCircleIcon size={14} aria-hidden="true" />
          )}
          <span>{fetchMsg.text}</span>
        </div>
      )}

      <div className="provider-editor-models">
        <div className="provider-editor-models-head">
          <h5 className="models-section-title">Models ({form.models.length})</h5>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="provider-inline-add-btn"
              onClick={() => void handleFetchIntoCustomForm()}
              disabled={fetching}
            >
              {fetching ? (
                <LoaderIcon size={12} className="settings-spinner" />
              ) : (
                <RefreshCwIcon size={12} />
              )}{' '}
              Fetch /models
            </button>
            <button type="button" className="provider-inline-add-btn" onClick={addModelRow}>
              <PlusIcon size={13} /> Add model
            </button>
          </div>
        </div>

        <div className="provider-model-editor-list">
          {form.models.map((row, index) => {
            const keyField = `model_${index}`;
            const idField = `model_${index}_id`;
            return (
              <div key={index} className="provider-model-editor-card">
                <div className="provider-model-editor-top">
                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-${keyField}`}>
                      Display Key <span className="required" aria-hidden="true">*</span>
                    </label>
                    <input
                      id={`${formId}-${keyField}`}
                      data-field={keyField}
                      className={inputClass(keyField)}
                      value={row.key}
                      onChange={(e) => updateModelRow(index, { key: e.target.value })}
                      placeholder="e.g. gpt-4o"
                      autoCorrect="off"
                      autoCapitalize="none"
                      spellCheck={false}
                      required
                      aria-invalid={Boolean(errors[keyField])}
                      aria-describedby={errors[keyField] ? `${formId}-${keyField}-err` : undefined}
                    />
                    {errors[keyField] && (
                      <span id={`${formId}-${keyField}-err`} className="field-error" role="alert">
                        {errors[keyField]}
                      </span>
                    )}
                  </div>

                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-${idField}`}>
                      Upstream Model ID <span className="required" aria-hidden="true">*</span>
                    </label>
                    <input
                      id={`${formId}-${idField}`}
                      data-field={idField}
                      className={inputClass(idField)}
                      value={row.model_id}
                      onChange={(e) => updateModelRow(index, { model_id: e.target.value })}
                      placeholder="e.g. nvidia/nemotron-3-ultra-550b-a55b"
                      autoCorrect="off"
                      autoCapitalize="none"
                      spellCheck={false}
                      required
                      aria-invalid={Boolean(errors[idField])}
                      aria-describedby={errors[idField] ? `${formId}-${idField}-err` : undefined}
                    />
                    {errors[idField] && (
                      <span id={`${formId}-${idField}-err`} className="field-error" role="alert">
                        {errors[idField]}
                      </span>
                    )}
                  </div>

                  <button
                    type="button"
                    className="model-row-delete provider-model-card-remove"
                    title="Remove model"
                    aria-label={`Remove model ${row.key || index + 1}`}
                    onClick={() => removeModelRow(index)}
                    disabled={form.models.length <= 1}
                  >
                    <TrashIcon size={14} />
                  </button>
                </div>

                <div className="provider-model-editor-bottom">
                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-ctx-${index}`}>
                      Context tokens
                    </label>
                    <input
                      id={`${formId}-ctx-${index}`}
                      className="settings-input"
                      type="number"
                      inputMode="numeric"
                      min={0}
                      value={row.max_context_tokens || ''}
                      onChange={(e) =>
                        updateModelRow(index, {
                          max_context_tokens: e.target.value ? Number(e.target.value) : undefined,
                        })
                      }
                      placeholder="Auto (128000)"
                    />
                  </div>

                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-out-${index}`}>
                      Max output
                    </label>
                    <input
                      id={`${formId}-out-${index}`}
                      className="settings-input"
                      type="number"
                      inputMode="numeric"
                      min={0}
                      value={row.max_tokens || ''}
                      onChange={(e) =>
                        updateModelRow(index, {
                          max_tokens: e.target.value ? Number(e.target.value) : undefined,
                        })
                      }
                      placeholder="Auto"
                    />
                  </div>

                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-reason-${index}`}>
                      Thinking Level
                    </label>
                    <select
                      id={`${formId}-reason-${index}`}
                      className="settings-input"
                      value={row.thinking_enabled || row.reasoning_effort ? row.reasoning_effort || 'on' : ''}
                      onChange={(e) => {
                        const val = e.target.value;
                        if (!val) {
                          updateModelRow(index, {
                            thinking_enabled: false,
                            reasoning_effort: undefined,
                          });
                        } else if (val === 'on') {
                          updateModelRow(index, {
                            thinking_enabled: true,
                            reasoning_effort: undefined,
                          });
                        } else {
                          updateModelRow(index, {
                            thinking_enabled: true,
                            reasoning_effort: val,
                          });
                        }
                      }}
                    >
                      <option value="">Off</option>
                      <option value="on">On (Default)</option>
                      <option value="low">Low</option>
                      <option value="medium">Medium</option>
                      <option value="high">High</option>
                      <option value="xhigh">X-High</option>
                      <option value="max">Max</option>
                    </select>
                  </div>

                  <div className="provider-model-editor-checks">
                    <label className="provider-check-label" htmlFor={`${formId}-vision-${index}`}>
                      <input
                        id={`${formId}-vision-${index}`}
                        type="checkbox"
                        checked={row.supports_images || false}
                        onChange={(e) =>
                          updateModelRow(index, { supports_images: e.target.checked })
                        }
                      />
                      <span>Vision</span>
                    </label>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      <div className="model-form-actions provider-editor-actions">
        <button type="button" className="btn-secondary" onClick={onCancel}>
          <XIcon size={14} /> Cancel
        </button>
        <button type="submit" className="btn-primary">
          <SaveIcon size={14} /> Save Provider
        </button>
      </div>
    </form>
  );
}

// ── Main Provider Studio Component ───────────────────────────────────

export default function ProviderTab() {
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const presets = useSelector((state: RootState) => state.settings.providerPresets);
  const backendCapsMap = useSelector((state: RootState) => state.settings.modelCapabilities);

  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [rightView, setRightView] = useState<RightPaneView>({ kind: 'detail' });
  const [searchQuery, setSearchQuery] = useState('');
  const [revealKey, setRevealKey] = useState(false);
  const [copiedField, setCopiedField] = useState<'url' | 'key' | null>(null);

  // Live Sync Models & Connection Test state on the active configured provider
  const [syncOpen, setSyncOpen] = useState(false);
  const [syncLoading, setSyncLoading] = useState(false);
  const [syncError, setSyncError] = useState<string | null>(null);
  const [syncResponse, setSyncResponse] = useState<DiscoverModelsResponse | null>(null);
  const [syncSelectedIds, setSyncSelectedIds] = useState<Set<string>>(new Set());
  const [syncFilter, setSyncFilter] = useState<ModelFilterMode>('chat');
  const [syncQuery, setSyncQuery] = useState('');

  const [testingConn, setTestingConn] = useState(false);
  const [connResult, setConnResult] = useState<ConnectionTestResponse | null>(null);

  // Per-model inline editor (saves atomically via updateModelSettings)
  const [inlineEditModelKey, setInlineEditModelKey] = useState<string | null>(null);

  const searchInputId = useId();
  const { confirm, dialogElement } = useConfirmDialog();

  useEffect(() => {
    if (presets.length === 0) {
      void dispatch(fetchProviderPresets());
    }
  }, [dispatch, presets.length]);

  const providerEntries = useMemo(
    () => (config ? Object.entries(config.providers) : []),
    [config],
  );
  const defaultModel = config?.default_model ?? '';

  const defaultProviderKey = useMemo(() => {
    const slash = defaultModel.indexOf('/');
    if (slash > 0) {
      const candidate = defaultModel.slice(0, slash);
      if (config?.providers[candidate]) return candidate;
    }
    return null;
  }, [config?.providers, defaultModel]);

  useEffect(() => {
    if (!config) return;
    if (selectedKey && config.providers[selectedKey]) return;
    setSelectedKey(defaultProviderKey ?? providerEntries[0]?.[0] ?? null);
  }, [config, defaultProviderKey, providerEntries, selectedKey]);

  // Reset per-provider transient UI state when switching selected provider
  useEffect(() => {
    setRevealKey(false);
    setCopiedField(null);
    setSyncOpen(false);
    setSyncResponse(null);
    setSyncError(null);
    setConnResult(null);
    setInlineEditModelKey(null);
  }, [selectedKey]);

  useEffect(() => {
    if (!copiedField) return;
    const timer = window.setTimeout(() => setCopiedField(null), 1400);
    return () => window.clearTimeout(timer);
  }, [copiedField]);

  const normalizedQuery = searchQuery.trim().toLowerCase();

  const filteredProviders = useMemo(() => {
    if (!normalizedQuery) return providerEntries;
    return providerEntries.filter(([key, provider]) => {
      if (
        key.toLowerCase().includes(normalizedQuery) ||
        (provider.name || '').toLowerCase().includes(normalizedQuery) ||
        (provider.base_url || '').toLowerCase().includes(normalizedQuery)
      ) {
        return true;
      }
      return Object.entries(provider.models).some(
        ([modelKey, model]) =>
          modelKey.toLowerCase().includes(normalizedQuery) ||
          model.model_id.toLowerCase().includes(normalizedQuery),
      );
    });
  }, [normalizedQuery, providerEntries]);

  // Presets already represented by a configured provider (matched by preset_id or host)
  const configuredPresetIds = useMemo(() => {
    const ids = new Set<string>();
    for (const [, provider] of providerEntries) {
      const matched = matchPresetForProvider(provider, presets);
      if (matched) ids.add(matched.id);
    }
    return ids;
  }, [presets, providerEntries]);

  // Quick-add popular list in left rail: well-known providers NOT yet configured
  const unconfiguredPresets = useMemo(() => {
    return presets.filter((p) => {
      if (configuredPresetIds.has(p.id)) return false;
      if (!normalizedQuery) return true;
      return (
        p.display_name.toLowerCase().includes(normalizedQuery) ||
        p.id.toLowerCase().includes(normalizedQuery) ||
        p.description.toLowerCase().includes(normalizedQuery)
      );
    });
  }, [configuredPresetIds, normalizedQuery, presets]);

  const activeProviderKey =
    selectedKey && config?.providers[selectedKey]
      ? selectedKey
      : filteredProviders[0]?.[0] ?? providerEntries[0]?.[0] ?? null;

  const activeProvider =
    activeProviderKey && config ? config.providers[activeProviderKey] : null;

  const activeMatchedPreset = useMemo(
    () => (activeProvider ? matchPresetForProvider(activeProvider, presets) : null),
    [activeProvider, presets],
  );

  const visibleModels = useMemo(() => {
    if (!activeProvider) return [];
    const all = Object.entries(activeProvider.models);
    if (!normalizedQuery) return all;
    const modelMatches = all.filter(
      ([modelKey, model]) =>
        modelKey.toLowerCase().includes(normalizedQuery) ||
        model.model_id.toLowerCase().includes(normalizedQuery),
    );
    return modelMatches.length > 0 ? modelMatches : all;
  }, [activeProvider, normalizedQuery]);

  const handleDeleteProvider = async (key: string) => {
    if (!config) return;
    const provider = config.providers[key];
    if (!provider) return;
    const names = Object.keys(provider.models)
      .slice(0, 6)
      .map((k) => `"${shortModelLabel(k)}"`)
      .join(', ');
    const extra = Object.keys(provider.models).length > 6 ? '…' : '';
    const ok = await confirm({
      title: 'Delete Provider',
      message: `Delete provider "${key}" and its models (${names}${extra})?`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      danger: true,
    });
    if (!ok) return;
    dispatch(deleteProvider(key));
    if (selectedKey === key) {
      const remaining = providerEntries.find(([k]) => k !== key)?.[0] ?? null;
      setSelectedKey(remaining);
    }
    setRightView({ kind: 'detail' });
  };

  const handleSetDefault = (providerKey: string, modelKey: string) => {
    if (!config) return;
    void dispatch(
      switchModel({
        modelKey: `${providerKey}/${modelKey}`,
        currentConfig: config,
      }),
    );
  };

  const handleCopyValue = async (field: 'url' | 'key', value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(field);
    } catch {
      // ignore clipboard errors
    }
  };

  const handleTestConnection = async () => {
    if (!activeProvider) return;
    setTestingConn(true);
    setConnResult(null);
    try {
      const res = await invoke<ConnectionTestResponse>('test_provider_connection', {
        baseUrl: activeProvider.base_url,
        apiKey: activeProvider.api_key,
        presetId: activeProvider.preset_id ?? activeMatchedPreset?.id ?? null,
        apiMode: activeProvider.api_mode ?? null,
      });
      setConnResult(res);
    } catch (err) {
      setConnResult({
        ok: false,
        latency_ms: 0,
        message: String(err),
      });
    } finally {
      setTestingConn(false);
    }
  };

  const handleSyncModels = async (refreshCatalog = false) => {
    if (!activeProvider) return;
    setSyncOpen(true);
    setSyncLoading(true);
    setSyncError(null);
    try {
      const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
        request: {
          base_url: activeProvider.base_url,
          api_key: activeProvider.api_key,
          preset_id: activeProvider.preset_id ?? activeMatchedPreset?.id ?? undefined,
          api_mode: activeProvider.api_mode ?? undefined,
          refresh_catalog: refreshCatalog,
        },
      });
      setSyncResponse(res);
      const existingModelIds = new Set(
        Object.values(activeProvider.models).map((m) => m.model_id),
      );
      setSyncSelectedIds(existingModelIds);
    } catch (err) {
      setSyncError(String(err));
    } finally {
      setSyncLoading(false);
    }
  };

  const handleApplySyncedModels = () => {
    if (!activeProvider || !activeProviderKey || !syncResponse) return;
    const discoveredById = new Map(syncResponse.models.map((m) => [m.model_id, m]));
    const nextModels: Record<string, ProviderModelEntry> = {};

    // Preserve all existing models whose model_id is still checked (or wasn't in the fetched list at all,
    // so manually configured private models are never accidentally deleted!).
    for (const [mKey, existing] of Object.entries(activeProvider.models)) {
      const inDiscovered = discoveredById.has(existing.model_id);
      if (!inDiscovered || syncSelectedIds.has(existing.model_id)) {
        const dm = discoveredById.get(existing.model_id);
        // Non-destructively enrich missing specs on existing models while keeping user overrides intact
        nextModels[mKey] = dm
          ? {
              ...existing,
              max_context_tokens: existing.max_context_tokens ?? (dm.context_tokens || undefined),
              max_tokens: existing.max_tokens ?? (dm.max_output_tokens || undefined),
              supports_images: existing.supports_images ?? dm.supports_images,
              supports_thinking: existing.supports_thinking ?? dm.supports_thinking,
              effort_levels:
                existing.effort_levels && existing.effort_levels.length > 0
                  ? existing.effort_levels
                  : dm.effort_levels.length > 0
                    ? dm.effort_levels
                    : undefined,
            }
          : existing;
      }
    }

    // Add newly checked discovered models
    const keptIds = new Set(Object.values(nextModels).map((m) => m.model_id));
    for (const modelId of syncSelectedIds) {
      if (keptIds.has(modelId)) continue;
      const dm = discoveredById.get(modelId);
      if (!dm) continue;
      let entryKey = dm.suggested_key || modelId;
      if (nextModels[entryKey]) {
        entryKey = modelId;
      }
      nextModels[entryKey] = discoveredModelToEntry(dm);
    }

    if (Object.keys(nextModels).length === 0) return;

    dispatch(
      updateProvider({
        oldKey: activeProviderKey,
        newKey: activeProviderKey,
        provider: {
          ...activeProvider,
          models: nextModels,
        },
      }),
    );
    setSyncOpen(false);
  };

  const handleRemoveSingleModel = (providerKey: string, modelKey: string) => {
    if (!config) return;
    const provider = config.providers[providerKey];
    if (!provider || Object.keys(provider.models).length <= 1) return;
    const nextModels = { ...provider.models };
    delete nextModels[modelKey];
    dispatch(
      updateProvider({
        oldKey: providerKey,
        newKey: providerKey,
        provider: {
          ...provider,
          models: nextModels,
        },
      }),
    );
    if (inlineEditModelKey === modelKey) setInlineEditModelKey(null);
  };

  const groupedCatalog = useMemo(() => {
    const order: ProviderPresetInfo['category'][] = ['official', 'aggregator', 'china', 'local'];
    return order
      .map((cat) => ({
        category: cat,
        label: categoryHeading(cat),
        items: presets.filter((p) => p.category === cat),
      }))
      .filter((g) => g.items.length > 0);
  }, [presets]);

  const existingActiveModelIds = useMemo(
    () =>
      activeProvider
        ? new Set(Object.values(activeProvider.models).map((m) => m.model_id))
        : new Set<string>(),
    [activeProvider],
  );

  if (!config) {
    return (
      <div className="settings-tab-content" style={{ padding: '20px 24px' }}>
        <div className="settings-empty">No configuration loaded.</div>
      </div>
    );
  }

  return (
    <div className="provider-studio">
      {/* Left rail: Configured providers (untouched) + Popular quick-add */}
      <aside className="provider-rail" aria-label="Model providers">
        <div className="provider-rail-top">
          <div className="provider-rail-title-row">
            <span className="provider-rail-heading">
              Providers <span className="provider-rail-total">{providerEntries.length}</span>
            </span>
            <button
              type="button"
              className="provider-rail-add-btn"
              onClick={() => setRightView({ kind: 'catalog' })}
              title="Add provider"
            >
              <PlusIcon size={13} />
              <span>Add</span>
            </button>
          </div>

          <search className="provider-rail-search">
            <label htmlFor={searchInputId} className="visually-hidden">
              Filter providers and models
            </label>
            <SearchIcon size={13} className="provider-rail-search-icon" aria-hidden="true" />
            <input
              id={searchInputId}
              type="search"
              className="provider-rail-search-input"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="Filter providers or models…"
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
            />
          </search>
        </div>

        <div className="provider-rail-list">
          {filteredProviders.length > 0 && (
            <div className="provider-rail-section-label">Configured</div>
          )}

          {filteredProviders.length === 0 && unconfiguredPresets.length === 0 ? (
            <div className="provider-rail-empty">
              {providerEntries.length === 0 ? 'No providers yet' : 'No matches'}
            </div>
          ) : (
            filteredProviders.map(([providerKey, provider]) => {
              const displayName = provider.name || providerKey;
              const modelCount = Object.keys(provider.models).length;
              const isSelected =
                rightView.kind === 'detail' && activeProviderKey === providerKey;
              const isDefaultHost = providerKey === defaultProviderKey;

              return (
                <button
                  key={providerKey}
                  type="button"
                  className={`provider-rail-item${isSelected ? ' is-selected' : ''}`}
                  aria-current={isSelected ? 'true' : undefined}
                  onClick={() => {
                    setSelectedKey(providerKey);
                    setRightView({ kind: 'detail' });
                  }}
                >
                  <span
                    className={`provider-rail-monogram${isDefaultHost ? ' is-default' : ''}`}
                    aria-hidden="true"
                  >
                    {providerMonogram(displayName)}
                  </span>
                  <span className="provider-rail-meta">
                    <span className="provider-rail-name">{displayName}</span>
                    <span className="provider-rail-host">{extractHost(provider.base_url)}</span>
                  </span>
                  <span className="provider-rail-trailing">
                    {isDefaultHost && (
                      <StarIcon
                        size={11}
                        className="provider-rail-star"
                        aria-label="Contains default model"
                      />
                    )}
                    <span className="provider-rail-count">{modelCount}</span>
                  </span>
                </button>
              );
            })
          )}

          {unconfiguredPresets.length > 0 && (
            <>
              <div className="provider-rail-section-label provider-rail-section-divider">
                Quick Connect
              </div>
              {unconfiguredPresets.map((preset) => {
                const isSelected =
                  rightView.kind === 'quick-connect' && rightView.preset.id === preset.id;
                return (
                  <button
                    key={preset.id}
                    type="button"
                    className={`provider-rail-item is-unconfigured${isSelected ? ' is-selected' : ''}`}
                    onClick={() => setRightView({ kind: 'quick-connect', preset })}
                  >
                    <span className="provider-rail-monogram" aria-hidden="true">
                      {providerMonogram(preset.display_name)}
                    </span>
                    <span className="provider-rail-meta">
                      <span className="provider-rail-name">{preset.display_name}</span>
                      <span className="provider-rail-host">
                        {preset.requires_api_key ? 'API key only' : 'Local · no key'}
                      </span>
                    </span>
                    <PlusIcon size={12} className="provider-rail-plus" aria-hidden="true" />
                  </button>
                );
              })}
            </>
          )}

          <button
            type="button"
            className={`provider-rail-item is-custom-trigger${rightView.kind === 'edit-form' && rightView.editKey === null ? ' is-selected' : ''}`}
            onClick={() =>
              setRightView({ kind: 'edit-form', editKey: null, appendBlankModel: false })
            }
          >
            <span className="provider-rail-monogram" aria-hidden="true">
              +
            </span>
            <span className="provider-rail-meta">
              <span className="provider-rail-name">Custom Provider</span>
              <span className="provider-rail-host">Any OpenAI / Anthropic API</span>
            </span>
          </button>
        </div>
      </aside>

      {/* Right inspector / quick-connect / catalog / form pane */}
      <section className="provider-inspector" aria-label="Provider details">
        {rightView.kind === 'catalog' ? (
          <div className="provider-catalog-view">
            <div className="provider-editor-header">
              <button
                type="button"
                className="provider-back-btn"
                onClick={() => setRightView({ kind: 'detail' })}
              >
                <ArrowLeftIcon size={14} />
                <span>Back</span>
              </button>
              <div className="provider-quick-heading">
                <h4 className="provider-editor-title">Add Model Provider</h4>
                <span className="provider-quick-desc">
                  Choose a well-known provider (just paste your API key) or configure a custom endpoint.
                </span>
              </div>
            </div>

            {groupedCatalog.map((group) => (
              <div key={group.category} className="provider-catalog-group">
                <h5 className="models-section-title">{group.label}</h5>
                <div className="provider-catalog-grid">
                  {group.items.map((preset) => {
                    const alreadyHas = configuredPresetIds.has(preset.id);
                    return (
                      <button
                        key={preset.id}
                        type="button"
                        className="provider-catalog-card"
                        onClick={() => setRightView({ kind: 'quick-connect', preset })}
                      >
                        <div className="provider-catalog-card-top">
                          <span className="provider-rail-monogram" aria-hidden="true">
                            {providerMonogram(preset.display_name)}
                          </span>
                          <span className="provider-catalog-card-name">
                            {preset.display_name}
                          </span>
                          {alreadyHas && <span className="provider-tag-muted">Configured</span>}
                        </div>
                        <span className="provider-catalog-card-desc">{preset.description}</span>
                        <span className="provider-catalog-card-meta">
                          {preset.requires_api_key ? 'API key · auto-fetch models' : 'Local · no key needed'}
                        </span>
                      </button>
                    );
                  })}
                </div>
              </div>
            ))}

            <div className="provider-catalog-group">
              <h5 className="models-section-title">Custom Endpoint</h5>
              <button
                type="button"
                className="provider-catalog-card is-custom-wide"
                onClick={() =>
                  setRightView({ kind: 'edit-form', editKey: null, appendBlankModel: false })
                }
              >
                <div className="provider-catalog-card-top">
                  <span className="provider-rail-monogram" aria-hidden="true">
                    <ServerIcon size={13} />
                  </span>
                  <span className="provider-catalog-card-name">Custom Provider</span>
                </div>
                <span className="provider-catalog-card-desc">
                  Connect any self-hosted vLLM, One-API, New-API, LiteLLM, or private OpenAI / Anthropic compatible endpoint.
                </span>
              </button>
            </div>
          </div>
        ) : rightView.kind === 'quick-connect' ? (
          <QuickConnectView
            preset={rightView.preset}
            existingProviders={config.providers}
            onSaved={(savedKey) => {
              setSelectedKey(savedKey);
              setRightView({ kind: 'detail' });
            }}
            onCancel={() => setRightView({ kind: 'detail' })}
          />
        ) : rightView.kind === 'edit-form' ? (
          <ProviderForm
            editKey={rightView.editKey}
            appendBlankModel={rightView.appendBlankModel}
            onSaved={(savedKey) => {
              setSelectedKey(savedKey);
              setRightView({ kind: 'detail' });
            }}
            onCancel={() => setRightView({ kind: 'detail' })}
          />
        ) : !activeProvider || !activeProviderKey ? (
          <div className="provider-inspector-empty">
            <ServerIcon size={24} className="provider-empty-icon" />
            <h4>No provider configured</h4>
            <p>Connect OpenAI, Anthropic, Gemini, OpenRouter, DeepSeek, local Ollama, or a custom endpoint.</p>
            <button
              type="button"
              className="btn-primary"
              onClick={() => setRightView({ kind: 'catalog' })}
            >
              <PlusIcon size={14} /> Add Provider
            </button>
          </div>
        ) : (
          <div className="provider-detail">
            {/* Compact header with Sync Models & Test Connection */}
            <header className="provider-detail-header">
              <div className="provider-detail-identity">
                <span
                  className={`provider-detail-monogram${activeProviderKey === defaultProviderKey ? ' is-default' : ''}`}
                  aria-hidden="true"
                >
                  {providerMonogram(activeProvider.name || activeProviderKey)}
                </span>
                <div className="provider-detail-heading">
                  <div className="provider-detail-title-row">
                    <h3>{activeProvider.name || activeProviderKey}</h3>
                    {activeProviderKey === defaultProviderKey && (
                      <span className="provider-active-pill">Default</span>
                    )}
                    {activeMatchedPreset && (
                      <span className="provider-tag-muted">{activeMatchedPreset.display_name}</span>
                    )}
                  </div>
                  <span className="provider-detail-subtitle">
                    {extractHost(activeProvider.base_url)}
                    <span aria-hidden="true"> · </span>
                    <span
                      className={`provider-key-status ${activeProvider.api_key || activeMatchedPreset?.requires_api_key === false ? 'is-set' : 'is-missing'}`}
                    >
                      {activeMatchedPreset?.requires_api_key === false
                        ? 'Local server'
                        : activeProvider.api_key
                          ? 'API key configured'
                          : 'API key missing'}
                    </span>
                  </span>
                </div>
              </div>

              <div className="provider-detail-actions">
                <button
                  type="button"
                  className="provider-action-pill is-accent"
                  onClick={() => void handleSyncModels(false)}
                  disabled={syncLoading}
                  title="Fetch available models and capabilities from this provider"
                >
                  {syncLoading ? (
                    <LoaderIcon size={12} className="settings-spinner" />
                  ) : (
                    <RefreshCwIcon size={12} />
                  )}
                  <span>{syncLoading ? 'Syncing…' : 'Sync Models'}</span>
                </button>
                <button
                  type="button"
                  className="provider-action-pill"
                  onClick={() => void handleTestConnection()}
                  disabled={testingConn}
                  title="Test connectivity"
                >
                  {testingConn ? (
                    <LoaderIcon size={12} className="settings-spinner" />
                  ) : (
                    <PlugIcon size={12} />
                  )}
                  <span>Test</span>
                </button>
                <button
                  type="button"
                  className="provider-action-pill"
                  onClick={() =>
                    setRightView({
                      kind: 'edit-form',
                      editKey: activeProviderKey,
                      appendBlankModel: false,
                    })
                  }
                >
                  <PencilIcon size={12} />
                  <span>Edit</span>
                </button>
                <button
                  type="button"
                  className="model-action-btn model-action-danger"
                  title="Delete provider"
                  aria-label={`Delete provider ${activeProvider.name || activeProviderKey}`}
                  onClick={() => void handleDeleteProvider(activeProviderKey)}
                >
                  <TrashIcon size={13} />
                </button>
              </div>
            </header>

            {/* Connection test result banner */}
            {connResult && (
              <div
                className={`provider-status-banner ${connResult.ok ? 'is-ok' : 'is-error'}`}
                role="status"
                aria-live="polite"
              >
                {connResult.ok ? (
                  <CheckCircleIcon size={14} aria-hidden="true" />
                ) : (
                  <AlertCircleIcon size={14} aria-hidden="true" />
                )}
                <span>
                  {connResult.message}
                  {connResult.latency_ms > 0 ? ` · ${connResult.latency_ms}ms` : ''}
                </span>
                <button
                  type="button"
                  className="provider-banner-dismiss"
                  aria-label="Dismiss"
                  onClick={() => setConnResult(null)}
                >
                  <XIcon size={12} />
                </button>
              </div>
            )}

            {/* Inline Live Model Sync Drawer */}
            {syncOpen && (
              <div className="provider-sync-drawer">
                <div className="provider-sync-drawer-head">
                  <div className="provider-sync-drawer-title">
                    <SparklesIcon size={13} aria-hidden="true" />
                    <span>Sync Available Models</span>
                    {syncResponse && (
                      <span className="provider-sync-meta">
                        {syncResponse.models.length} found · {syncResponse.latency_ms}ms
                      </span>
                    )}
                  </div>
                  <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                    <button
                      type="button"
                      className="provider-inline-add-btn"
                      onClick={() => void handleSyncModels(true)}
                      disabled={syncLoading}
                    >
                      <RefreshCwIcon size={11} /> Refresh catalog
                    </button>
                    <button
                      type="button"
                      className="provider-conn-icon-btn"
                      aria-label="Close sync panel"
                      onClick={() => setSyncOpen(false)}
                    >
                      <XIcon size={13} />
                    </button>
                  </div>
                </div>

                {syncError && (
                  <div className="provider-status-banner is-error" role="alert">
                    <AlertCircleIcon size={14} aria-hidden="true" />
                    <span>{syncError}</span>
                  </div>
                )}

                {syncResponse?.warning && (
                  <div className="provider-status-banner" role="status">
                    <span>{syncResponse.warning}</span>
                  </div>
                )}

                {syncLoading && !syncResponse ? (
                  <div className="provider-sync-loading">
                    <LoaderIcon size={15} className="settings-spinner" />
                    <span>Fetching models &amp; specs…</span>
                  </div>
                ) : syncResponse && syncResponse.models.length > 0 ? (
                  <>
                    <DiscoveredModelPicker
                      models={syncResponse.models}
                      selectedIds={syncSelectedIds}
                      existingIds={existingActiveModelIds}
                      onToggleId={(id) =>
                        setSyncSelectedIds((prev) => {
                          const next = new Set(prev);
                          if (next.has(id)) next.delete(id);
                          else next.add(id);
                          return next;
                        })
                      }
                      onSelectMany={(ids, select) =>
                        setSyncSelectedIds((prev) => {
                          const next = new Set(prev);
                          for (const id of ids) {
                            if (select) next.add(id);
                            else next.delete(id);
                          }
                          return next;
                        })
                      }
                      filter={syncFilter}
                      onFilterChange={setSyncFilter}
                      query={syncQuery}
                      onQueryChange={setSyncQuery}
                    />
                    <div className="provider-sync-drawer-footer">
                      <span className="provider-sync-hint">
                        Unchecked manual models not in the remote list are kept safely.
                      </span>
                      <div style={{ display: 'flex', gap: 8 }}>
                        <button
                          type="button"
                          className="btn-secondary"
                          onClick={() => setSyncOpen(false)}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          className="btn-primary"
                          onClick={handleApplySyncedModels}
                          disabled={syncSelectedIds.size === 0 && Object.keys(activeProvider.models).length === 0}
                        >
                          <CheckIcon size={13} /> Apply Selection ({syncSelectedIds.size})
                        </button>
                      </div>
                    </div>
                  </>
                ) : null}
              </div>
            )}

            {/* Progressive disclosure for Endpoint URL & API Key */}
            <details className="provider-conn-details">
              <summary className="provider-conn-summary">
                <ChevronRightIcon size={13} className="provider-conn-chevron" aria-hidden="true" />
                <GlobeIcon size={12} className="provider-conn-icon" aria-hidden="true" />
                <span className="provider-conn-summary-text">Connection &amp; credentials</span>
                <span className="provider-conn-summary-host">{activeProvider.base_url}</span>
              </summary>

              <div className="provider-conn-body">
                <div className="provider-conn-row">
                  <span className="provider-conn-label">Base URL</span>
                  <code className="provider-conn-value">{activeProvider.base_url || '—'}</code>
                  {activeProvider.base_url && (
                    <button
                      type="button"
                      className="provider-conn-icon-btn"
                      onClick={() => void handleCopyValue('url', activeProvider.base_url)}
                      title="Copy Base URL"
                      aria-label="Copy Base URL"
                    >
                      {copiedField === 'url' ? (
                        <CheckIcon size={12} color="var(--success)" />
                      ) : (
                        <CopyIcon size={12} />
                      )}
                    </button>
                  )}
                </div>

                <div className="provider-conn-row">
                  <span className="provider-conn-label">API Key</span>
                  <code className="provider-conn-value">
                    {!activeProvider.api_key
                      ? '—'
                      : revealKey
                        ? activeProvider.api_key
                        : '••••••••••••••••••••'}
                  </code>
                  {activeProvider.api_key && (
                    <div className="provider-conn-row-actions">
                      <button
                        type="button"
                        className="provider-conn-icon-btn"
                        aria-pressed={revealKey}
                        aria-label={revealKey ? 'Hide API key' : 'Show API key'}
                        title={revealKey ? 'Hide API key' : 'Show API key'}
                        onClick={() => setRevealKey((v) => !v)}
                      >
                        {revealKey ? <EyeOffIcon size={12} /> : <EyeIcon size={12} />}
                      </button>
                      <button
                        type="button"
                        className="provider-conn-icon-btn"
                        onClick={() => void handleCopyValue('key', activeProvider.api_key)}
                        title="Copy API key"
                        aria-label="Copy API key"
                      >
                        {copiedField === 'key' ? (
                          <CheckIcon size={12} color="var(--success)" />
                        ) : (
                          <CopyIcon size={12} />
                        )}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            </details>

            {/* Hairline Models List with inline per-model tuning */}
            <div className="provider-models-section">
              <div className="provider-models-section-head">
                <span className="provider-models-heading">Models ({visibleModels.length})</span>
                <div style={{ display: 'flex', gap: 6 }}>
                  <button
                    type="button"
                    className="provider-inline-add-btn"
                    onClick={() => void handleSyncModels(false)}
                    disabled={syncLoading}
                  >
                    <RefreshCwIcon size={12} /> Fetch models
                  </button>
                  <button
                    type="button"
                    className="provider-inline-add-btn"
                    onClick={() =>
                      setRightView({
                        kind: 'edit-form',
                        editKey: activeProviderKey,
                        appendBlankModel: true,
                      })
                    }
                  >
                    <PlusIcon size={12} /> Add manual
                  </button>
                </div>
              </div>

              {visibleModels.length === 0 ? (
                <div className="provider-models-empty">
                  No models added for this provider yet. Click <strong>Sync Models</strong> to fetch available models.
                </div>
              ) : (
                <div className="provider-model-rows" role="list">
                  {visibleModels.map(([modelKey, model]) => {
                    const compositeKey = `${activeProviderKey}/${modelKey}`;
                    const isDefault = compositeKey === defaultModel;
                    const primaryLabel = model.display_name || shortModelLabel(modelKey);
                    const showSubtitle = Boolean(model.model_id && model.model_id !== primaryLabel);

                    const caps = resolveEffectiveCapabilities(
                      model.model_id,
                      model,
                      backendCapsMap[compositeKey] ?? null,
                    );
                    const ctxLabel = formatTokenCount(
                      model.max_context_tokens || caps.context_tokens || activeProvider.max_context_tokens,
                    );
                    const outLabel = formatTokenCount(
                      model.max_tokens || caps.max_output_tokens || activeProvider.max_tokens,
                    );
                    const supportsVision = caps.supports_images;

                    const numericSpecs: string[] = [];
                    if (ctxLabel) numericSpecs.push(`${ctxLabel} ctx`);
                    if (outLabel) numericSpecs.push(`${outLabel} out`);

                    const capabilities: string[] = [];
                    if (model.reasoning_effort) {
                      capabilities.push(`Think: ${formatEffortLabel(model.reasoning_effort)}`);
                    } else if (model.thinking_enabled) {
                      capabilities.push('Thinking');
                    } else if (caps.supports_thinking) {
                      capabilities.push('Think: Off');
                    }
                    if (supportsVision) {
                      capabilities.push('Vision');
                    }

                    const isInlineEditing = inlineEditModelKey === modelKey;
                    const effortChoices =
                      caps.effort_levels.length > 0
                        ? caps.effort_levels
                        : FALLBACK_EFFORT_LEVELS;

                    return (
                      <div key={modelKey} role="listitem" className="provider-model-row-wrap">
                        <div className={`provider-model-row${isDefault ? ' is-default' : ''}`}>
                          <div className="provider-model-identity">
                            <span className="provider-model-primary" title={modelKey}>
                              {primaryLabel}
                            </span>
                            {showSubtitle && (
                              <span className="provider-model-subid" title={model.model_id}>
                                {model.model_id}
                              </span>
                            )}
                          </div>

                          <div className="provider-model-meta-col">
                            {numericSpecs.length > 0 && (
                              <span className="provider-model-limits">
                                {numericSpecs.join(' · ')}
                              </span>
                            )}
                            {capabilities.length > 0 && (
                              <span className="provider-model-caps">
                                {capabilities.map((cap) => (
                                  <span key={cap} className="provider-cap-chip">
                                    {cap}
                                  </span>
                                ))}
                              </span>
                            )}
                          </div>

                          <div className="provider-model-action-col">
                            <button
                              type="button"
                              className={`provider-conn-icon-btn provider-model-tune-btn${isInlineEditing ? ' is-open' : ''}`}
                              title="Configure model settings"
                              aria-label={`Configure ${primaryLabel}`}
                              aria-expanded={isInlineEditing}
                              onClick={() =>
                                setInlineEditModelKey(isInlineEditing ? null : modelKey)
                              }
                            >
                              <SlidersIcon size={12} />
                            </button>

                            {isDefault ? (
                              <span className="provider-default-pill">
                                <StarIcon size={11} /> Default
                              </span>
                            ) : (
                              <button
                                type="button"
                                className="provider-set-default-btn"
                                onClick={() => handleSetDefault(activeProviderKey, modelKey)}
                              >
                                <StarIcon size={11} />
                                <span>Set default</span>
                              </button>
                            )}
                          </div>
                        </div>

                        {isInlineEditing && (
                          <div className="provider-model-inline-editor">
                            <div className="provider-inline-field">
                              <label className="model-form-label">Thinking Level</label>
                              <select
                                className="settings-input"
                                value={
                                  model.thinking_enabled || model.reasoning_effort
                                    ? model.reasoning_effort || 'on'
                                    : 'off'
                                }
                                onChange={(e) => {
                                  const v = e.target.value;
                                  void dispatch(
                                    updateModelSettings({
                                      modelKey: compositeKey,
                                      patch:
                                        v === 'off'
                                          ? { thinking_enabled: false, reasoning_effort: null }
                                          : v === 'on'
                                            ? { thinking_enabled: true, reasoning_effort: null }
                                            : { thinking_enabled: true, reasoning_effort: v },
                                      currentConfig: config,
                                    }),
                                  );
                                }}
                              >
                                {!caps.always_thinking && <option value="off">Off</option>}
                                <option value="on">On (Default)</option>
                                {effortChoices.map((lvl) => (
                                  <option key={lvl} value={lvl}>
                                    {formatEffortLabel(lvl)}
                                  </option>
                                ))}
                              </select>
                            </div>

                            <div className="provider-inline-field">
                              <label className="model-form-label">Context tokens</label>
                              <input
                                type="number"
                                className="settings-input"
                                defaultValue={model.max_context_tokens || caps.context_tokens || ''}
                                onBlur={(e) => {
                                  const num = Number(e.target.value);
                                  if (num > 0 && num !== model.max_context_tokens) {
                                    void dispatch(
                                      updateModelSettings({
                                        modelKey: compositeKey,
                                        patch: { max_context_tokens: num },
                                        currentConfig: config,
                                      }),
                                    );
                                  }
                                }}
                              />
                            </div>

                            <div className="provider-inline-field">
                              <label className="model-form-label">Max output</label>
                              <input
                                type="number"
                                className="settings-input"
                                defaultValue={model.max_tokens || caps.max_output_tokens || ''}
                                onBlur={(e) => {
                                  const num = Number(e.target.value);
                                  if (num > 0 && num !== model.max_tokens) {
                                    void dispatch(
                                      updateModelSettings({
                                        modelKey: compositeKey,
                                        patch: { max_tokens: num },
                                        currentConfig: config,
                                      }),
                                    );
                                  }
                                }}
                              />
                            </div>

                            <div className="provider-inline-actions">
                              <label className="provider-check-label">
                                <input
                                  type="checkbox"
                                  checked={supportsVision}
                                  onChange={(e) =>
                                    void dispatch(
                                      updateModelSettings({
                                        modelKey: compositeKey,
                                        patch: { supports_images: e.target.checked },
                                        currentConfig: config,
                                      }),
                                    )
                                  }
                                />
                                <span>Vision</span>
                              </label>
                              {Object.keys(activeProvider.models).length > 1 && (
                                <button
                                  type="button"
                                  className="provider-inline-remove-btn"
                                  onClick={() =>
                                    handleRemoveSingleModel(activeProviderKey, modelKey)
                                  }
                                  title="Remove model from provider"
                                >
                                  <TrashIcon size={12} /> Remove
                                </button>
                              )}
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}
      </section>

      {dialogElement}
    </div>
  );
}
