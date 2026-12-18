import { memo, useCallback, useEffect, useId, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import ExternalLinkIcon from 'lucide-react/dist/esm/icons/external-link.mjs';
import EyeIcon from 'lucide-react/dist/esm/icons/eye.mjs';
import EyeOffIcon from 'lucide-react/dist/esm/icons/eye-off.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import SaveIcon from 'lucide-react/dist/esm/icons/save.mjs';
import SlidersIcon from 'lucide-react/dist/esm/icons/sliders.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import { useAppDispatch } from '../../../hooks/useAppDispatch';
import {
  setDefaultModel,
  upsertProvider,
  type ApiMode,
  type DiscoverModelsResponse,
  type ProviderConfig,
  type ProviderModelEntry,
  type ProviderPresetInfo,
} from '../../../features/settings/settingsSlice';
import {
  API_MODE_OPTIONS,
  discoveredModelToEntry,
  manualModelToEntry,
  pickInitialDiscoveredIds,
  providerMonogram,
  resolveProviderApiKey,
  resolveProviderApiMode,
  uniqueProviderKey,
  type ModelFilterMode,
} from '../../../features/settings/providerUtils';
import { resolveSupportsImages } from '../../../utils/modelCapabilities';
import { openExternalUrl } from '../../../utils/openExternalUrl';
import { DiscoveredModelPicker } from './DiscoveredModelPicker';

export const QuickConnectView = memo(function QuickConnectView({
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
  const existingProvidersRef = useRef(existingProviders);
  existingProvidersRef.current = existingProviders;

  const [providerKey, setProviderKey] = useState(() =>
    uniqueProviderKey(preset.id, existingProviders),
  );
  const [regionId, setRegionId] = useState(preset.regional_urls[0]?.id ?? '');
  const [baseUrl, setBaseUrl] = useState(
    preset.regional_urls[0]?.base_url ?? preset.default_base_url,
  );
  const [apiMode, setApiMode] = useState<ApiMode | ''>(preset.default_api_mode || '');
  const [apiKey, setApiKey] = useState(preset.requires_api_key ? '' : preset.id);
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
  const discoverySeqRef = useRef(0);

  // Reset only when switching to a different preset (never on unrelated Redux config updates).
  const initializedPresetIdRef = useRef(preset.id);
  useEffect(() => {
    if (initializedPresetIdRef.current === preset.id) return;
    initializedPresetIdRef.current = preset.id;
    discoverySeqRef.current += 1;
    setProviderKey(uniqueProviderKey(preset.id, existingProvidersRef.current));
    const firstRegion = preset.regional_urls[0];
    setRegionId(firstRegion?.id ?? '');
    setBaseUrl(firstRegion?.base_url ?? preset.default_base_url);
    setApiMode(preset.default_api_mode || '');
    setApiKey(preset.requires_api_key ? '' : preset.id);
    setShowKey(false);
    setFetching(false);
    setDiscovery(null);
    setFetchError(null);
    setSelectedIds(new Set());
    setManualModels([]);
    setManualModelId('');
    setFilter('chat');
    setSearchQuery('');
    setSubmitError(null);
    setMakeDefault(false);
  }, [preset]);

  const runDiscovery = useCallback(
    async (
      refreshCatalog = false,
      overrides?: { baseUrl?: string; apiKey?: string; apiMode?: ApiMode | '' },
    ) => {
      const targetUrl = (overrides?.baseUrl ?? baseUrl).trim();
      const targetKey = preset.requires_api_key
        ? (overrides?.apiKey ?? apiKey).trim()
        : '';
      const targetMode = resolveProviderApiMode(overrides?.apiMode ?? apiMode, preset);
      if (preset.requires_api_key && !targetKey) {
        setFetchError('Enter your API key first to fetch available models.');
        return;
      }
      const reqSeq = ++discoverySeqRef.current;
      setFetching(true);
      setFetchError(null);
      setSubmitError(null);
      try {
        const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
          request: {
            base_url: targetUrl,
            api_key: targetKey,
            preset_id: preset.id,
            api_mode: targetMode,
            refresh_catalog: refreshCatalog,
          },
        });
        if (reqSeq !== discoverySeqRef.current) return;
        setDiscovery(res);
        setSelectedIds(new Set(pickInitialDiscoveredIds(res.models)));
      } catch (err) {
        if (reqSeq !== discoverySeqRef.current) return;
        setFetchError(String(err));
      } finally {
        if (reqSeq === discoverySeqRef.current) {
          setFetching(false);
        }
      }
    },
    [apiKey, apiMode, baseUrl, preset],
  );

  // Local providers (Ollama / LM Studio) require no key — auto-scan on open.
  // Pass explicit preset fields so switching from a cloud preset NEVER sends the prior cloud API key.
  useEffect(() => {
    if (!preset.requires_api_key) {
      const targetUrl = preset.regional_urls[0]?.base_url ?? preset.default_base_url;
      void runDiscovery(false, {
        baseUrl: targetUrl,
        apiKey: '',
        apiMode: preset.default_api_mode || '',
      });
    }
    // Only auto-scan when switching to a no-key local preset.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preset.id]);

  useEffect(
    () => () => {
      discoverySeqRef.current += 1;
    },
    [],
  );

  const handleRegionSelect = (id: string, url: string) => {
    setRegionId(id);
    setBaseUrl(url);
  };

  const toggleModelId = useCallback((modelId: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(modelId)) next.delete(modelId);
      else next.add(modelId);
      return next;
    });
    setSubmitError(null);
  }, []);

  const handleSelectMany = useCallback((ids: string[], select: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      for (const id of ids) {
        if (select) next.add(id);
        else next.delete(id);
      }
      return next;
    });
  }, []);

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
      const { key, entry } = manualModelToEntry(rawId);
      if (!modelsMap[key]) {
        modelsMap[key] = entry;
      }
    }

    // Fallback to preset's recommended starter models if none fetched or entered manually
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
      api_mode: resolveProviderApiMode(apiMode, preset),
      base_url: baseUrl.trim(),
      api_key: resolveProviderApiKey(apiKey, preset),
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
                onClick={(e) => {
                  e.preventDefault();
                  void openExternalUrl(preset.key_url);
                }}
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
                {API_MODE_OPTIONS.map((opt) => (
                  <option key={opt.value || 'auto'} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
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
});
