import { useState, useEffect, useCallback, useMemo, useRef, useId } from 'react';
import { useSelector } from 'react-redux';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { RootState } from '../../store';
import {
  upsertProvider,
  deleteProvider,
  setDefaultModel,
  updateProvider,
  type ProviderModelEntry,
} from '../../features/settings/settingsSlice';
import { useConfirmDialog } from '../ui/DialogManager';
import { resolveSupportsImages } from '../../utils/modelCapabilities';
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

interface ModelRow {
  key: string;
  model_id: string;
  temperature?: number;
  max_tokens?: number;
  system_prompt?: string;
  max_context_tokens?: number;
  reasoning_effort?: string;
  thinking_enabled?: boolean;
  supports_images?: boolean;
}

interface ProviderFormData {
  provider_key: string;
  provider_name: string;
  base_url: string;
  api_key: string;
  models: ModelRow[];
}

const EMPTY_FORM: ProviderFormData = {
  provider_key: '',
  provider_name: '',
  base_url: '',
  api_key: '',
  models: [{ key: '', model_id: '' }],
};

interface ProviderPreset {
  label: string;
  key: string;
  baseUrl: string;
}

const PROVIDER_PRESETS: ProviderPreset[] = [
  { label: 'OpenAI', key: 'openai', baseUrl: 'https://api.openai.com/v1' },
  { label: 'Anthropic', key: 'anthropic', baseUrl: 'https://api.anthropic.com/v1' },
  { label: 'OpenRouter', key: 'openrouter', baseUrl: 'https://openrouter.ai/api/v1' },
  { label: 'DeepSeek', key: 'deepseek', baseUrl: 'https://api.deepseek.com/v1' },
  { label: 'NVIDIA NIM', key: 'nvidia', baseUrl: 'https://integrate.api.nvidia.com/v1' },
  { label: 'Volcengine', key: 'volcengine', baseUrl: 'https://ark.cn-beijing.volces.com/api/v3' },
  { label: 'Ollama', key: 'ollama', baseUrl: 'http://localhost:11434/v1' },
];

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

function formatTokenCount(tokens?: number): string | null {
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

function modelRowToEntry(row: ModelRow): ProviderModelEntry {
  return {
    model_id: row.model_id,
    temperature: row.temperature,
    max_context_tokens: row.max_context_tokens || undefined,
    max_tokens: row.max_tokens || undefined,
    reasoning_effort: row.reasoning_effort || undefined,
    thinking_enabled: row.thinking_enabled || false,
    supports_images: row.supports_images,
  };
}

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
  const formId = useId();
  const formRef = useRef<HTMLFormElement>(null);

  useEffect(() => {
    setShowApiKey(false);
    setErrors({});
    if (editKey && config?.providers[editKey]) {
      const provider = config.providers[editKey];
      const existingModels: ModelRow[] = Object.entries(provider.models).map(([k, m]) => ({
        key: k,
        model_id: m.model_id,
        temperature: m.temperature,
        max_context_tokens: m.max_context_tokens,
        max_tokens: m.max_tokens,
        reasoning_effort: m.reasoning_effort,
        thinking_enabled: m.thinking_enabled,
        supports_images: resolveSupportsImages(m.model_id, m.supports_images),
      }));
      if (appendBlankModel || existingModels.length === 0) {
        existingModels.push({ key: '', model_id: '' });
      }
      setForm({
        provider_key: editKey,
        provider_name: provider.name ?? '',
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

  const applyPreset = (preset: ProviderPreset) => {
    setForm((prev) => ({
      ...prev,
      provider_key: prev.provider_key.trim() ? prev.provider_key : preset.key,
      base_url: preset.baseUrl,
    }));
    setErrors((prev) => {
      const next = { ...prev };
      delete next.provider_key;
      delete next.base_url;
      return next;
    });
  };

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

  const validate = (): Record<string, string> => {
    const next: Record<string, string> = {};
    if (!form.provider_key.trim()) next.provider_key = 'Provider key is required';
    if (!form.base_url.trim()) next.base_url = 'Base URL is required';
    if (!form.api_key.trim()) next.api_key = 'API Key is required';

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
    const providerData = {
      name: trimmedKey,
      base_url: form.base_url.trim(),
      api_key: form.api_key.trim(),
      max_context_tokens: existingProvider?.max_context_tokens ?? 32768,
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
        <button
          type="button"
          className="provider-back-btn"
          onClick={onCancel}
        >
          <ArrowLeftIcon size={14} />
          <span>Back</span>
        </button>
        <h4 id={headingId} className="provider-editor-title">
          {editKey ? `Edit ${editKey}` : 'Add Provider'}
        </h4>
      </div>

      {!editKey && (
        <div className="provider-presets-bar">
          <span className="provider-presets-label">Quick presets</span>
          <div className="provider-presets-chips">
            {PROVIDER_PRESETS.map((preset) => (
              <button
                key={preset.key}
                type="button"
                className="provider-preset-chip"
                onClick={() => applyPreset(preset)}
              >
                {preset.label}
              </button>
            ))}
          </div>
        </div>
      )}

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
              placeholder="e.g. openai, nvidia, deepseek"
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
            placeholder="https://api.openai.com/v1"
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
      </div>

      <div className="provider-editor-models">
        <div className="provider-editor-models-head">
          <h5 className="models-section-title">Models ({form.models.length})</h5>
          <button type="button" className="provider-inline-add-btn" onClick={addModelRow}>
            <PlusIcon size={13} /> Add model
          </button>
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
                      placeholder="128000"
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
                      placeholder="16384"
                    />
                  </div>

                  <div className="model-form-field">
                    <label className="model-form-label" htmlFor={`${formId}-reason-${index}`}>
                      Reasoning
                    </label>
                    <select
                      id={`${formId}-reason-${index}`}
                      className="settings-input"
                      value={row.reasoning_effort || ''}
                      onChange={(e) =>
                        updateModelRow(index, {
                          reasoning_effort: e.target.value || undefined,
                        })
                      }
                    >
                      <option value="">Off</option>
                      <option value="low">Low</option>
                      <option value="medium">Medium</option>
                      <option value="high">High</option>
                      <option value="xhigh">X-High</option>
                      <option value="max">Max</option>
                    </select>
                  </div>

                  <div className="provider-model-editor-checks">
                    <label className="provider-check-label" htmlFor={`${formId}-think-${index}`}>
                      <input
                        id={`${formId}-think-${index}`}
                        type="checkbox"
                        checked={row.thinking_enabled || false}
                        onChange={(e) =>
                          updateModelRow(index, { thinking_enabled: e.target.checked })
                        }
                      />
                      <span>Thinking</span>
                    </label>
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

export default function ProviderTab() {
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [appendBlankModel, setAppendBlankModel] = useState(false);
  const [isCreating, setIsCreating] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [revealKey, setRevealKey] = useState(false);
  const [copiedField, setCopiedField] = useState<'url' | 'key' | null>(null);
  const searchInputId = useId();
  const { confirm, dialogElement } = useConfirmDialog();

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

  // Keep selectedKey valid and default to the active default provider on first open.
  useEffect(() => {
    if (!config) return;
    if (selectedKey && config.providers[selectedKey]) return;
    setSelectedKey(defaultProviderKey ?? providerEntries[0]?.[0] ?? null);
  }, [config, defaultProviderKey, providerEntries, selectedKey]);

  // Reset revealed API key when switching providers.
  useEffect(() => {
    setRevealKey(false);
    setCopiedField(null);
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

  const activeProviderKey =
    selectedKey && config?.providers[selectedKey]
      ? selectedKey
      : filteredProviders[0]?.[0] ?? providerEntries[0]?.[0] ?? null;

  const activeProvider = activeProviderKey && config ? config.providers[activeProviderKey] : null;

  const visibleModels = useMemo(() => {
    if (!activeProvider) return [];
    const all = Object.entries(activeProvider.models);
    if (!normalizedQuery) return all;
    // If the provider itself matched by name/URL, show all its models unless specific models match too.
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
    if (editingKey === key) {
      setEditingKey(null);
      setAppendBlankModel(false);
    }
  };

  const handleSetDefault = (providerKey: string, modelKey: string) => {
    dispatch(setDefaultModel(`${providerKey}/${modelKey}`));
  };

  const handleCopyValue = async (field: 'url' | 'key', value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(field);
    } catch {
      // ignore clipboard errors
    }
  };

  const openCreateForm = () => {
    setIsCreating(true);
    setEditingKey(null);
    setAppendBlankModel(false);
  };

  const openEditForm = (key: string, withNewModel = false) => {
    setIsCreating(false);
    setEditingKey(key);
    setAppendBlankModel(withNewModel);
  };

  const closeForm = () => {
    setIsCreating(false);
    setEditingKey(null);
    setAppendBlankModel(false);
  };

  if (!config) {
    return (
      <div className="settings-tab-content" style={{ padding: '20px 24px' }}>
        <div className="settings-empty">No configuration loaded.</div>
      </div>
    );
  }

  const isEditing = isCreating || editingKey !== null;

  return (
    <div className="provider-studio">
      {/* Left rail: all providers visible & filterable at a glance */}
      <aside className="provider-rail" aria-label="Configured model providers">
        <div className="provider-rail-top">
          <div className="provider-rail-title-row">
            <span className="provider-rail-heading">
              Providers <span className="provider-rail-total">{providerEntries.length}</span>
            </span>
            <button
              type="button"
              className="provider-rail-add-btn"
              onClick={openCreateForm}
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
          {filteredProviders.length === 0 ? (
            <div className="provider-rail-empty">
              {providerEntries.length === 0 ? 'No providers yet' : 'No matches'}
            </div>
          ) : (
            filteredProviders.map(([providerKey, provider]) => {
              const displayName = provider.name || providerKey;
              const modelCount = Object.keys(provider.models).length;
              const isSelected = !isCreating && activeProviderKey === providerKey;
              const isDefaultHost = providerKey === defaultProviderKey;

              return (
                <button
                  key={providerKey}
                  type="button"
                  className={`provider-rail-item${isSelected ? ' is-selected' : ''}`}
                  aria-current={isSelected ? 'true' : undefined}
                  onClick={() => {
                    setSelectedKey(providerKey);
                    closeForm();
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
        </div>
      </aside>

      {/* Right inspector / form pane */}
      <section className="provider-inspector" aria-label="Provider details">
        {isEditing ? (
          <ProviderForm
            editKey={isCreating ? null : editingKey}
            appendBlankModel={appendBlankModel}
            onSaved={(savedKey) => {
              setSelectedKey(savedKey);
              closeForm();
            }}
            onCancel={closeForm}
          />
        ) : !activeProvider || !activeProviderKey ? (
          <div className="provider-inspector-empty">
            <ServerIcon size={24} className="provider-empty-icon" />
            <h4>No provider configured</h4>
            <p>Connect an OpenAI-compatible, Anthropic, or local model endpoint to get started.</p>
            <button type="button" className="btn-primary" onClick={openCreateForm}>
              <PlusIcon size={14} /> Add Provider
            </button>
          </div>
        ) : (
          <div className="provider-detail">
            {/* Compact header */}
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
                  </div>
                  <span className="provider-detail-subtitle">
                    {extractHost(activeProvider.base_url)}
                    <span aria-hidden="true"> · </span>
                    <span
                      className={`provider-key-status ${activeProvider.api_key ? 'is-set' : 'is-missing'}`}
                    >
                      {activeProvider.api_key ? 'API key configured' : 'API key missing'}
                    </span>
                  </span>
                </div>
              </div>

              <div className="provider-detail-actions">
                <button
                  type="button"
                  className="provider-action-pill"
                  onClick={() => openEditForm(activeProviderKey, false)}
                >
                  <PencilIcon size={12} />
                  <span>Edit</span>
                </button>
                <button
                  type="button"
                  className="model-action-btn model-action-danger"
                  title="Delete provider"
                  aria-label={`Delete provider ${activeProvider.name || activeProviderKey}`}
                  onClick={() => handleDeleteProvider(activeProviderKey)}
                >
                  <TrashIcon size={13} />
                </button>
              </div>
            </header>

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
                      onClick={() => handleCopyValue('url', activeProvider.base_url)}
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
                        onClick={() => handleCopyValue('key', activeProvider.api_key)}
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

            {/* Hairline Models List — clean typography, zero pill soup, 1-click per-model default */}
            <div className="provider-models-section">
              <div className="provider-models-section-head">
                <span className="provider-models-heading">
                  Models ({visibleModels.length})
                </span>
                <button
                  type="button"
                  className="provider-inline-add-btn"
                  onClick={() => openEditForm(activeProviderKey, true)}
                >
                  <PlusIcon size={12} /> Add model
                </button>
              </div>

              {visibleModels.length === 0 ? (
                <div className="provider-models-empty">
                  No models added for this provider yet.
                </div>
              ) : (
                <div className="provider-model-rows" role="list">
                  {visibleModels.map(([modelKey, model]) => {
                    const compositeKey = `${activeProviderKey}/${modelKey}`;
                    const isDefault = compositeKey === defaultModel;
                    const primaryLabel = shortModelLabel(modelKey);
                    const showSubtitle =
                      model.model_id &&
                      model.model_id !== primaryLabel;
                    const ctxLabel = formatTokenCount(
                      model.max_context_tokens || activeProvider.max_context_tokens,
                    );
                    const outLabel = formatTokenCount(
                      model.max_tokens || activeProvider.max_tokens,
                    );
                    const supportsVision = resolveSupportsImages(
                      model.model_id,
                      model.supports_images,
                    );

                    const numericSpecs: string[] = [];
                    if (ctxLabel) numericSpecs.push(`${ctxLabel} ctx`);
                    if (outLabel) numericSpecs.push(`${outLabel} out`);

                    const capabilities: string[] = [];
                    if (model.reasoning_effort) {
                      capabilities.push(`Reason: ${model.reasoning_effort}`);
                    }
                    if (model.thinking_enabled) {
                      capabilities.push('Thinking');
                    }
                    if (supportsVision) {
                      capabilities.push('Vision');
                    }

                    return (
                      <div
                        key={modelKey}
                        role="listitem"
                        className={`provider-model-row${isDefault ? ' is-default' : ''}`}
                      >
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
