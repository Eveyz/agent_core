import { memo, useCallback, useEffect, useId, useRef, useState } from 'react';
import { useSelector } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import EyeIcon from 'lucide-react/dist/esm/icons/eye.mjs';
import EyeOffIcon from 'lucide-react/dist/esm/icons/eye-off.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import SaveIcon from 'lucide-react/dist/esm/icons/save.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import type { RootState } from '../../../store';
import { useAppDispatch } from '../../../hooks/useAppDispatch';
import {
  updateProvider,
  upsertProvider,
  type ApiMode,
  type DiscoverModelsResponse,
  type ProviderConfig,
  type ProviderModelEntry,
} from '../../../features/settings/settingsSlice';
import { isLocalBaseUrl } from '../../../features/settings/providerReadiness';
import {
  API_MODE_OPTIONS,
  discoveredModelToEntry,
  EMPTY_PROVIDER_FORM,
  modelRowToEntry,
  type ModelRow,
  type ProviderFormData,
} from '../../../features/settings/providerUtils';
import { resolveSupportsImages } from '../../../utils/modelCapabilities';

function buildInitialForm(
  editKey: string | null,
  appendBlankModel: boolean,
  providers: Record<string, ProviderConfig> | undefined,
): ProviderFormData {
  if (editKey && providers?.[editKey]) {
    const provider = providers[editKey];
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
    return {
      provider_key: editKey,
      provider_name: provider.name ?? '',
      preset_id: provider.preset_id,
      api_mode: provider.api_mode,
      base_url: provider.base_url,
      api_key: provider.api_key,
      models: existingModels,
    };
  }
  return EMPTY_PROVIDER_FORM;
}

export const ProviderForm = memo(function ProviderForm({
  editKey,
  appendBlankModel = false,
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
  const configRef = useRef(config);
  configRef.current = config;

  const [form, setForm] = useState<ProviderFormData>(() =>
    buildInitialForm(editKey, appendBlankModel, config?.providers),
  );
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [showApiKey, setShowApiKey] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [fetchMsg, setFetchMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const formId = useId();
  const formRef = useRef<HTMLFormElement>(null);
  const fetchSeqRef = useRef(0);

  // Only re-initialize when switching target provider or blank-model mode —
  // never wipe unsaved edits when an unrelated `config` update arrives.
  const initTokenRef = useRef(`${editKey ?? '__new__'}:${appendBlankModel ? 1 : 0}`);
  useEffect(() => {
    const token = `${editKey ?? '__new__'}:${appendBlankModel ? 1 : 0}`;
    if (initTokenRef.current === token) return;
    initTokenRef.current = token;
    fetchSeqRef.current += 1;
    setShowApiKey(false);
    setFetching(false);
    setErrors({});
    setFetchMsg(null);
    setForm(buildInitialForm(editKey, appendBlankModel, configRef.current?.providers));
  }, [editKey, appendBlankModel]);

  useEffect(
    () => () => {
      fetchSeqRef.current += 1;
    },
    [],
  );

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
    const reqSeq = ++fetchSeqRef.current;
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
      if (reqSeq !== fetchSeqRef.current) return;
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
      if (reqSeq !== fetchSeqRef.current) return;
      setFetchMsg({ ok: false, text: String(err) });
    } finally {
      if (reqSeq === fetchSeqRef.current) {
        setFetching(false);
      }
    }
  };

  const validate = (): Record<string, string> => {
    const next: Record<string, string> = {};
    if (!form.provider_key.trim()) next.provider_key = 'Provider key is required';
    if (!form.base_url.trim()) next.base_url = 'Base URL is required';
    if (!form.api_key.trim() && !isLocalBaseUrl(form.base_url)) {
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
              {API_MODE_OPTIONS.map((opt) => (
                <option key={opt.value || 'auto'} value={opt.value}>
                  {opt.label}
                </option>
              ))}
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
});
