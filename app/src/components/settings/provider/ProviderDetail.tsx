import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import EyeIcon from 'lucide-react/dist/esm/icons/eye.mjs';
import EyeOffIcon from 'lucide-react/dist/esm/icons/eye-off.mjs';
import GlobeIcon from 'lucide-react/dist/esm/icons/globe.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import PencilIcon from 'lucide-react/dist/esm/icons/pencil.mjs';
import PlugIcon from 'lucide-react/dist/esm/icons/plug.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import SlidersIcon from 'lucide-react/dist/esm/icons/sliders.mjs';
import SparklesIcon from 'lucide-react/dist/esm/icons/sparkles.mjs';
import StarIcon from 'lucide-react/dist/esm/icons/star.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import { useAppDispatch } from '../../../hooks/useAppDispatch';
import { useCopyFeedback } from '../../../hooks/useCopyFeedback';
import {
  switchModel,
  updateModelSettings,
  updateProvider,
  type AppConfig,
  type ConnectionTestResponse,
  type DiscoverModelsResponse,
  type ProviderConfig,
  type ProviderModelEntry,
  type ProviderPresetInfo,
} from '../../../features/settings/settingsSlice';
import {
  discoveredModelToEntry,
  extractHost,
  formatTokenCount,
  providerMonogram,
  type ModelFilterMode,
} from '../../../features/settings/providerUtils';
import {
  FALLBACK_EFFORT_LEVELS,
  formatEffortLabel,
  resolveEffectiveCapabilities,
  type ModelCapabilities,
} from '../../../utils/modelCapabilities';
import { shortModelLabel } from '../../agents/agentIdentity';
import { DiscoveredModelPicker } from './DiscoveredModelPicker';

export interface ProviderDetailProps {
  config: AppConfig;
  providerKey: string;
  provider: ProviderConfig;
  matchedPreset: ProviderPresetInfo | null;
  defaultModel: string;
  isDefaultHost: boolean;
  normalizedQuery: string;
  backendCapsMap: Record<string, ModelCapabilities>;
  onEdit: (appendBlankModel: boolean) => void;
  onDelete: (providerKey: string) => void;
}

export const ProviderDetail = memo(function ProviderDetail({
  config,
  providerKey,
  provider,
  matchedPreset,
  defaultModel,
  isDefaultHost,
  normalizedQuery,
  backendCapsMap,
  onEdit,
  onDelete,
}: ProviderDetailProps) {
  const dispatch = useAppDispatch();

  const [revealKey, setRevealKey] = useState(false);
  const urlCopy = useCopyFeedback(1400);
  const keyCopy = useCopyFeedback(1400);

  const [syncOpen, setSyncOpen] = useState(false);
  const [syncLoading, setSyncLoading] = useState(false);
  const [syncError, setSyncError] = useState<string | null>(null);
  const [syncResponse, setSyncResponse] = useState<DiscoverModelsResponse | null>(null);
  const [syncSelectedIds, setSyncSelectedIds] = useState<Set<string>>(new Set());
  const [syncFilter, setSyncFilter] = useState<ModelFilterMode>('chat');
  const [syncQuery, setSyncQuery] = useState('');

  const [testingConn, setTestingConn] = useState(false);
  const [connResult, setConnResult] = useState<ConnectionTestResponse | null>(null);
  const [inlineEditModelKey, setInlineEditModelKey] = useState<string | null>(null);
  const testSeqRef = useRef(0);
  const syncSeqRef = useRef(0);

  // Reset per-provider transient UI state & cancel in-flight requests when switching selected provider
  useEffect(() => {
    testSeqRef.current += 1;
    syncSeqRef.current += 1;
    setRevealKey(false);
    setSyncOpen(false);
    setSyncLoading(false);
    setSyncResponse(null);
    setSyncError(null);
    setTestingConn(false);
    setConnResult(null);
    setInlineEditModelKey(null);
  }, [providerKey]);

  useEffect(
    () => () => {
      testSeqRef.current += 1;
      syncSeqRef.current += 1;
    },
    [],
  );

  const visibleModels = useMemo(() => {
    const all = Object.entries(provider.models);
    if (!normalizedQuery) return all;
    const modelMatches = all.filter(
      ([modelKey, model]) =>
        modelKey.toLowerCase().includes(normalizedQuery) ||
        model.model_id.toLowerCase().includes(normalizedQuery),
    );
    return modelMatches.length > 0 ? modelMatches : all;
  }, [provider, normalizedQuery]);

  const existingModelIds = useMemo(
    () => new Set(Object.values(provider.models).map((m) => m.model_id)),
    [provider],
  );

  const handleSetDefault = (modelKey: string) => {
    void dispatch(
      switchModel({
        modelKey: `${providerKey}/${modelKey}`,
        currentConfig: config,
      }),
    );
  };

  const handleTestConnection = async () => {
    const reqSeq = ++testSeqRef.current;
    setTestingConn(true);
    setConnResult(null);
    try {
      const res = await invoke<ConnectionTestResponse>('test_provider_connection', {
        baseUrl: provider.base_url,
        apiKey: provider.api_key,
        presetId: provider.preset_id ?? matchedPreset?.id ?? null,
        apiMode: provider.api_mode ?? null,
      });
      if (reqSeq !== testSeqRef.current) return;
      setConnResult(res);
    } catch (err) {
      if (reqSeq !== testSeqRef.current) return;
      setConnResult({
        ok: false,
        latency_ms: 0,
        message: String(err),
      });
    } finally {
      if (reqSeq === testSeqRef.current) {
        setTestingConn(false);
      }
    }
  };

  const handleSyncModels = async (refreshCatalog = false) => {
    const reqSeq = ++syncSeqRef.current;
    setSyncOpen(true);
    setSyncLoading(true);
    setSyncError(null);
    try {
      const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
        request: {
          base_url: provider.base_url,
          api_key: provider.api_key,
          preset_id: provider.preset_id ?? matchedPreset?.id ?? undefined,
          api_mode: provider.api_mode ?? undefined,
          refresh_catalog: refreshCatalog,
        },
      });
      if (reqSeq !== syncSeqRef.current) return;
      setSyncResponse(res);
      setSyncSelectedIds(new Set(Object.values(provider.models).map((m) => m.model_id)));
    } catch (err) {
      if (reqSeq !== syncSeqRef.current) return;
      setSyncError(String(err));
    } finally {
      if (reqSeq === syncSeqRef.current) {
        setSyncLoading(false);
      }
    }
  };

  const handleToggleSyncId = useCallback((id: string) => {
    setSyncSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const handleSelectManySync = useCallback((ids: string[], select: boolean) => {
    setSyncSelectedIds((prev) => {
      const next = new Set(prev);
      for (const id of ids) {
        if (select) next.add(id);
        else next.delete(id);
      }
      return next;
    });
  }, []);

  const handleApplySyncedModels = () => {
    if (!syncResponse) return;
    const discoveredById = new Map(syncResponse.models.map((m) => [m.model_id, m]));
    const nextModels: Record<string, ProviderModelEntry> = {};

    for (const [mKey, existing] of Object.entries(provider.models)) {
      const inDiscovered = discoveredById.has(existing.model_id);
      if (!inDiscovered || syncSelectedIds.has(existing.model_id)) {
        const dm = discoveredById.get(existing.model_id);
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
        oldKey: providerKey,
        newKey: providerKey,
        provider: {
          ...provider,
          models: nextModels,
        },
      }),
    );
    setSyncOpen(false);
  };

  const handleRemoveSingleModel = (modelKey: string) => {
    if (Object.keys(provider.models).length <= 1) return;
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

  return (
    <div className="provider-detail">
      <header className="provider-detail-header">
        <div className="provider-detail-identity">
          <span
            className={`provider-detail-monogram${isDefaultHost ? ' is-default' : ''}`}
            aria-hidden="true"
          >
            {providerMonogram(provider.name || providerKey)}
          </span>
          <div className="provider-detail-heading">
            <div className="provider-detail-title-row">
              <h3>{provider.name || providerKey}</h3>
              {isDefaultHost && <span className="provider-active-pill">Default</span>}
              {matchedPreset && (
                <span className="provider-tag-muted">{matchedPreset.display_name}</span>
              )}
            </div>
            <span className="provider-detail-subtitle">
              {extractHost(provider.base_url)}
              <span aria-hidden="true"> · </span>
              <span
                className={`provider-key-status ${provider.api_key || matchedPreset?.requires_api_key === false ? 'is-set' : 'is-missing'}`}
              >
                {matchedPreset?.requires_api_key === false
                  ? 'Local server'
                  : provider.api_key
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
            onClick={() => onEdit(false)}
          >
            <PencilIcon size={12} />
            <span>Edit</span>
          </button>
          <button
            type="button"
            className="model-action-btn model-action-danger"
            title="Delete provider"
            aria-label={`Delete provider ${provider.name || providerKey}`}
            onClick={() => onDelete(providerKey)}
          >
            <TrashIcon size={13} />
          </button>
        </div>
      </header>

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
                existingIds={existingModelIds}
                onToggleId={handleToggleSyncId}
                onSelectMany={handleSelectManySync}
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
                    disabled={syncSelectedIds.size === 0 && Object.keys(provider.models).length === 0}
                  >
                    <CheckIcon size={13} /> Apply Selection ({syncSelectedIds.size})
                  </button>
                </div>
              </div>
            </>
          ) : null}
        </div>
      )}

      <details className="provider-conn-details">
        <summary className="provider-conn-summary">
          <ChevronRightIcon size={13} className="provider-conn-chevron" aria-hidden="true" />
          <GlobeIcon size={12} className="provider-conn-icon" aria-hidden="true" />
          <span className="provider-conn-summary-text">Connection &amp; credentials</span>
          <span className="provider-conn-summary-host">{provider.base_url}</span>
        </summary>

        <div className="provider-conn-body">
          <div className="provider-conn-row">
            <span className="provider-conn-label">Base URL</span>
            <code className="provider-conn-value">{provider.base_url || '—'}</code>
            {provider.base_url && (
              <button
                type="button"
                className="provider-conn-icon-btn"
                onClick={() => urlCopy.copy(provider.base_url)}
                title="Copy Base URL"
                aria-label="Copy Base URL"
              >
                {urlCopy.copied ? (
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
              {!provider.api_key
                ? '—'
                : revealKey
                  ? provider.api_key
                  : '••••••••••••••••••••'}
            </code>
            {provider.api_key && (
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
                  onClick={() => keyCopy.copy(provider.api_key)}
                  title="Copy API key"
                  aria-label="Copy API key"
                >
                  {keyCopy.copied ? (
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
              onClick={() => onEdit(true)}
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
              const compositeKey = `${providerKey}/${modelKey}`;
              const isDefault = compositeKey === defaultModel;
              const primaryLabel = model.display_name || shortModelLabel(modelKey);
              const showSubtitle = Boolean(model.model_id && model.model_id !== primaryLabel);

              const caps = resolveEffectiveCapabilities(
                model.model_id,
                model,
                backendCapsMap[compositeKey] ?? null,
              );
              const ctxLabel = formatTokenCount(
                model.max_context_tokens || caps.context_tokens || provider.max_context_tokens,
              );
              const outLabel = formatTokenCount(
                model.max_tokens || caps.max_output_tokens || provider.max_tokens,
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
                caps.effort_levels.length > 0 ? caps.effort_levels : FALLBACK_EFFORT_LEVELS;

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
                        onClick={() => setInlineEditModelKey(isInlineEditing ? null : modelKey)}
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
                          onClick={() => handleSetDefault(modelKey)}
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
                        {Object.keys(provider.models).length > 1 && (
                          <button
                            type="button"
                            className="provider-inline-remove-btn"
                            onClick={() => handleRemoveSingleModel(modelKey)}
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
  );
});
