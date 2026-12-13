import { memo, useState, useCallback, useEffect, useMemo, useId } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import EyeIcon from 'lucide-react/dist/esm/icons/eye.mjs';
import EyeOffIcon from 'lucide-react/dist/esm/icons/eye-off.mjs';
import GlobeIcon from 'lucide-react/dist/esm/icons/globe.mjs';
import SunIcon from 'lucide-react/dist/esm/icons/sun.mjs';
import MoonIcon from 'lucide-react/dist/esm/icons/moon.mjs';
import MonitorIcon from 'lucide-react/dist/esm/icons/monitor.mjs';
import ArrowRightIcon from 'lucide-react/dist/esm/icons/arrow-right.mjs';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import FolderOpenIcon from 'lucide-react/dist/esm/icons/folder-open.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  closeOnboarding,
  dismissOnboarding,
  fetchProviderPresets,
  saveConfig,
  setAppearance,
  setPermissionLevel,
  switchModel,
  type ApiMode,
  type AppConfig,
  type DiscoveredModel,
  type DiscoverModelsResponse,
  type ProviderConfig,
  type ProviderModelEntry,
  type ProviderPresetInfo,
} from '../../features/settings/settingsSlice';
import {
  PERMISSION_LEVELS,
  resolveActivePermissionLevel,
} from '../../features/settings/permissionLevels';
import {
  hasConfiguredProvider,
  isUntouchedDefaultScaffold,
} from '../../features/settings/providerReadiness';
import { createProject } from '../../features/project/projectSlice';
import type { AppearanceMode } from '../../features/settings/themePresets';

const FEATURED_PRESET_IDS = [
  'openai',
  'anthropic',
  'gemini',
  'deepseek',
  'openrouter',
  'zhipu',
  'dashscope',
  'ollama',
];

const CUSTOM_ID = '__custom__';

const ONBOARDING_PERMISSION_IDS = new Set(['developer', 'standard', 'strict', 'permissive']);

function formatTokensCompact(tokens?: number): string | null {
  if (!tokens || tokens <= 0) return null;
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (tokens >= 1_000) {
    return `${Math.round(tokens / 1_000)}K`;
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

function discoveredToEntry(model: DiscoveredModel): ProviderModelEntry {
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

export const OnboardingView = memo(function OnboardingView() {
  const { t, i18n } = useTranslation();
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const presets = useSelector((state: RootState) => state.settings.providerPresets);
  const appearance = useSelector((state: RootState) => state.settings.appearance);

  const [step, setStep] = useState<1 | 2>(1);
  const [selectedPresetId, setSelectedPresetId] = useState<string>('openai');
  const [showAllProviders, setShowAllProviders] = useState(false);

  // Step 1 form state
  const [customName, setCustomName] = useState('');
  const [baseUrl, setBaseUrl] = useState('https://api.openai.com/v1');
  const [apiKey, setApiKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [manualModelId, setManualModelId] = useState('');

  // Discovery state
  const [discovering, setDiscovering] = useState(false);
  const [discoveredModels, setDiscoveredModels] = useState<DiscoveredModel[]>([]);
  const [selectedModelIds, setSelectedModelIds] = useState<Set<string>>(new Set());
  const [defaultModelId, setDefaultModelId] = useState<string>('');
  const [statusMsg, setStatusMsg] = useState<{ kind: 'error' | 'ok'; text: string } | null>(null);
  const [savingProvider, setSavingProvider] = useState(false);

  // Step 2 workspace picker feedback
  const [openedFolderPath, setOpenedFolderPath] = useState<string | null>(null);

  const apiKeyId = useId();
  const baseUrlId = useId();
  const customNameId = useId();
  const manualModelIdInput = useId();
  const statusId = useId();

  useEffect(() => {
    if (presets.length === 0) {
      void dispatch(fetchProviderPresets());
    }
  }, [dispatch, presets.length]);

  const { featuredPresets, extraPresets } = useMemo(() => {
    const byId = new Map<string, ProviderPresetInfo>();
    for (const p of presets) byId.set(p.id, p);
    const featured: ProviderPresetInfo[] = [];
    for (const id of FEATURED_PRESET_IDS) {
      const hit = byId.get(id);
      if (hit) featured.push(hit);
    }
    const featuredSet = new Set(featured.map((p) => p.id));
    const extra = presets.filter((p) => !featuredSet.has(p.id));
    return { featuredPresets: featured, extraPresets: extra };
  }, [presets]);

  const activePreset = useMemo(
    () => (selectedPresetId === CUSTOM_ID ? null : presets.find((p) => p.id === selectedPresetId) ?? null),
    [presets, selectedPresetId],
  );

  // Sync baseUrl when selecting a preset
  const handleSelectPreset = useCallback(
    (id: string) => {
      setSelectedPresetId(id);
      setStatusMsg(null);
      setDiscoveredModels([]);
      setSelectedModelIds(new Set());
      setDefaultModelId('');
      setManualModelId('');
      if (id === CUSTOM_ID) {
        setBaseUrl('');
        return;
      }
      const preset = presets.find((p) => p.id === id);
      if (preset) {
        setBaseUrl(preset.default_base_url);
      }
    },
    [presets],
  );

  const runDiscovery = useCallback(
    async (overrideBaseUrl?: string) => {
      const urlToUse = (overrideBaseUrl ?? baseUrl).trim();
      const requiresKey = activePreset ? activePreset.requires_api_key : false;
      if (!urlToUse) {
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.missingBaseUrl', {
            defaultValue: 'Please enter a Base URL first.',
          }),
        });
        return;
      }
      if (requiresKey && !apiKey.trim()) {
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.missingApiKey', {
            defaultValue: 'Please paste your API key first.',
          }),
        });
        return;
      }

      setDiscovering(true);
      setStatusMsg(null);
      try {
        const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
          request: {
            base_url: urlToUse,
            api_key: apiKey.trim(),
            preset_id: activePreset?.id,
            api_mode: activePreset?.default_api_mode,
            refresh_catalog: false,
          },
        });
        const chatModels = res.models.filter((m) => m.is_chat_model);
        const list = chatModels.length > 0 ? chatModels : res.models;
        setDiscoveredModels(list);

        if (list.length > 0) {
          const recommended = list.filter((m) => m.recommended).slice(0, 4);
          const picks = recommended.length > 0 ? recommended : list.slice(0, 3);
          setSelectedModelIds(new Set(picks.map((m) => m.model_id)));
          setDefaultModelId(picks[0].model_id);
          setStatusMsg({
            kind: 'ok',
            text: t('onboarding.step1.foundModels', {
              count: list.length,
              defaultValue: `Connected · found ${list.length} models`,
            }),
          });
        } else {
          setStatusMsg({
            kind: 'error',
            text: t('onboarding.step1.noModelsFound', {
              defaultValue:
                'Connected, but no chat models were returned. You can enter a model ID below.',
            }),
          });
        }
      } catch (err) {
        // Fallback to preset's curated recommended models if available so users aren't dead-ended
        const errStr = String(err);
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.discoveryFailed', {
            error: errStr,
            defaultValue: `Could not fetch models automatically: ${errStr}`,
          }),
        });
      } finally {
        setDiscovering(false);
      }
    },
    [activePreset, apiKey, baseUrl, t],
  );

  // Auto-scan local Ollama / LM Studio once selected
  useEffect(() => {
    if (activePreset && !activePreset.requires_api_key && discoveredModels.length === 0) {
      void runDiscovery(activePreset.default_base_url);
    }
    // Only trigger when switching to a no-key local preset
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activePreset?.id]);

  const handleUseRecommendedFallback = useCallback(() => {
    if (!activePreset || activePreset.recommended_models.length === 0) return;
    const synthesized: DiscoveredModel[] = activePreset.recommended_models.map((rm) => ({
      model_id: rm.model_id,
      suggested_key: rm.key,
      display_name: rm.label,
      context_tokens: 128_000,
      supports_thinking: false,
      always_thinking: false,
      effort_levels: [],
      supports_images: true,
      context_presets: [],
      is_chat_model: true,
      recommended: true,
      source: 'fallback',
    }));
    setDiscoveredModels(synthesized);
    setSelectedModelIds(new Set(synthesized.slice(0, 3).map((m) => m.model_id)));
    setDefaultModelId(synthesized[0].model_id);
    setStatusMsg({
      kind: 'ok',
      text: t('onboarding.step1.usingRecommended', {
        count: synthesized.length,
        defaultValue: `Loaded ${synthesized.length} recommended models`,
      }),
    });
  }, [activePreset, t]);

  const handleToggleModel = useCallback((modelId: string) => {
    setSelectedModelIds((prev) => {
      const next = new Set(prev);
      if (next.has(modelId)) {
        if (next.size <= 1) return prev; // keep at least one selected
        next.delete(modelId);
      } else {
        next.add(modelId);
      }
      return next;
    });
  }, []);

  const canSaveStep1 = useMemo(() => {
    if (savingProvider || !config) return false;
    if (!baseUrl.trim()) return false;
    if (activePreset?.requires_api_key && !apiKey.trim()) return false;
    return selectedModelIds.size > 0 || manualModelId.trim().length > 0;
  }, [activePreset, apiKey, baseUrl, config, manualModelId, savingProvider, selectedModelIds.size]);

  const handleSaveProviderAndContinue = useCallback(async () => {
    if (!config || !canSaveStep1) return;
    setSavingProvider(true);
    setStatusMsg(null);
    try {
      const cleanedProviders: Record<string, ProviderConfig> = {};
      for (const [k, p] of Object.entries(config.providers)) {
        if (!isUntouchedDefaultScaffold(k, p)) {
          cleanedProviders[k] = p;
        }
      }

      const rawName =
        activePreset?.id ?? (customName.trim() || 'custom');
      const providerKey = uniqueProviderKey(rawName, cleanedProviders);
      const modelsMap: Record<string, ProviderModelEntry> = {};
      let chosenDefaultKey = '';

      for (const m of discoveredModels) {
        if (!selectedModelIds.has(m.model_id)) continue;
        const entryKey = m.suggested_key || m.model_id;
        modelsMap[entryKey] = discoveredToEntry(m);
        if (m.model_id === defaultModelId || !chosenDefaultKey) {
          chosenDefaultKey = entryKey;
        }
      }

      const manual = manualModelId.trim();
      if (manual) {
        const key = manual.includes('/') ? manual.slice(manual.lastIndexOf('/') + 1) : manual;
        if (!modelsMap[key]) {
          modelsMap[key] = {
            model_id: manual,
            thinking_enabled: false,
          };
        }
        if (!chosenDefaultKey) chosenDefaultKey = key;
      }

      if (!chosenDefaultKey) {
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.selectAtLeastOne', {
            defaultValue: 'Select or enter at least one model to continue.',
          }),
        });
        setSavingProvider(false);
        return;
      }

      const newProvider: ProviderConfig = {
        name: activePreset?.display_name ?? (customName.trim() || providerKey),
        base_url: baseUrl.trim(),
        api_key: apiKey.trim(),
        preset_id: activePreset?.id,
        api_mode: (activePreset?.default_api_mode ?? 'chat_completions') as ApiMode,
        max_context_tokens: 128_000,
        react_enabled: true,
        max_iterations: 100,
        request_timeout_secs: 1800,
        models: modelsMap,
      };

      const fullDefaultModel = `${providerKey}/${chosenDefaultKey}`;
      const nextConfig: AppConfig = {
        ...config,
        default_model: fullDefaultModel,
        providers: {
          ...cleanedProviders,
          [providerKey]: newProvider,
        },
      };

      await dispatch(saveConfig(nextConfig)).unwrap();
      await dispatch(switchModel({ modelKey: fullDefaultModel, currentConfig: nextConfig })).unwrap();
      setStep(2);
    } catch (err) {
      setStatusMsg({
        kind: 'error',
        text: String(err),
      });
    } finally {
      setSavingProvider(false);
    }
  }, [
    activePreset,
    apiKey,
    baseUrl,
    canSaveStep1,
    config,
    customName,
    defaultModelId,
    discoveredModels,
    dispatch,
    manualModelId,
    selectedModelIds,
    t,
  ]);

  const handleToggleLanguage = useCallback(() => {
    const nextLang = i18n.language?.startsWith('zh') ? 'en' : 'zh';
    void i18n.changeLanguage(nextLang);
    try {
      localStorage.setItem('agent_core_language', nextLang);
    } catch {
      // ignore
    }
  }, [i18n]);

  const handleCycleAppearance = useCallback(() => {
    const order: AppearanceMode[] = ['system', 'dark', 'light'];
    const next = order[(order.indexOf(appearance) + 1) % order.length];
    dispatch(setAppearance(next));
  }, [appearance, dispatch]);

  const handleOpenFolder = useCallback(async () => {
    try {
      const selected = await openDialog({ directory: true, multiple: false });
      if (selected && typeof selected === 'string') {
        setOpenedFolderPath(selected);
        await dispatch(createProject(selected));
      }
    } catch {
      // ignore if outside Tauri
    }
  }, [dispatch]);

  const handleSkip = useCallback(() => {
    dispatch(dismissOnboarding());
  }, [dispatch]);

  const handleFinish = useCallback(() => {
    dispatch(dismissOnboarding());
    dispatch(closeOnboarding());
  }, [dispatch]);

  const activePermissionId = resolveActivePermissionLevel(
    config?.permissions?.mode,
    config?.permissions?.auto_allow_up_to,
  );
  const alreadyHasProvider = hasConfiguredProvider(config);

  const AppearanceIcon =
    appearance === 'light' ? SunIcon : appearance === 'dark' ? MoonIcon : MonitorIcon;

  const visiblePermissions = useMemo(
    () => PERMISSION_LEVELS.filter((p) => ONBOARDING_PERMISSION_IDS.has(p.id)),
    [],
  );

  return (
    <div className="onboarding-shell">
      <div className="onboarding-card">
        <div className="onboarding-topbar">
          <ol className="onboarding-steps" aria-label={t('onboarding.progressLabel', { defaultValue: 'Setup progress' })}>
            <li
              className={`onboarding-step-pill${step === 1 ? ' is-active' : ' is-done'}`}
              aria-current={step === 1 ? 'step' : undefined}
            >
              <span className="onboarding-step-dot" aria-hidden="true">
                {step > 1 ? <CheckIcon size={11} /> : '1'}
              </span>
              <span>{t('onboarding.steps.model', { defaultValue: 'Model' })}</span>
            </li>
            <li className="onboarding-step-sep" aria-hidden="true" />
            <li
              className={`onboarding-step-pill${step === 2 ? ' is-active' : ''}`}
              aria-current={step === 2 ? 'step' : undefined}
            >
              <span className="onboarding-step-dot" aria-hidden="true">2</span>
              <span>{t('onboarding.steps.preferences', { defaultValue: 'Preferences' })}</span>
            </li>
          </ol>

          <div className="onboarding-topbar-right">
            <button
              type="button"
              className="onboarding-util-btn"
              onClick={handleToggleLanguage}
              title={t('settings.general.language', { defaultValue: 'Language' })}
            >
              <GlobeIcon size={13} aria-hidden="true" />
              <span>{i18n.language?.startsWith('zh') ? '中文' : 'EN'}</span>
            </button>
            <button
              type="button"
              className="onboarding-util-btn"
              onClick={handleCycleAppearance}
              title={t('settings.general.appearance', { defaultValue: 'Appearance' })}
              aria-label={t('settings.general.appearance', { defaultValue: 'Appearance' })}
            >
              <AppearanceIcon size={13} aria-hidden="true" />
            </button>
            <button type="button" className="onboarding-util-btn" onClick={handleSkip}>
              {alreadyHasProvider
                ? t('onboarding.close', { defaultValue: 'Close' })
                : t('onboarding.skip', { defaultValue: 'Skip for now' })}
            </button>
          </div>
        </div>

        {step === 1 ? (
          <>
            <div className="onboarding-header">
              <h1 className="onboarding-title">
                {t('onboarding.step1.title', { defaultValue: 'Connect your first model' })}
              </h1>
              <p className="onboarding-subtitle">
                {t('onboarding.step1.subtitle', {
                  defaultValue:
                    'Pick a provider and paste your API key — or scan local Ollama models with no key required.',
                })}
              </p>
            </div>

            <div className="onboarding-preset-grid" role="radiogroup" aria-label={t('onboarding.step1.chooseProvider', { defaultValue: 'Choose provider' })}>
              {featuredPresets.map((preset) => {
                const selected = selectedPresetId === preset.id;
                return (
                  <button
                    key={preset.id}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    className={`onboarding-preset-btn${selected ? ' is-selected' : ''}`}
                    onClick={() => handleSelectPreset(preset.id)}
                  >
                    <span className="onboarding-preset-name">{preset.display_name}</span>
                    <span className="onboarding-preset-meta">
                      {preset.requires_api_key
                        ? t('onboarding.step1.apiKeyTag', { defaultValue: 'API key' })
                        : t('onboarding.step1.localTag', { defaultValue: 'Local · No key' })}
                    </span>
                  </button>
                );
              })}
            </div>

            {showAllProviders && (
              <div className="onboarding-preset-grid">
                {extraPresets.map((preset) => {
                  const selected = selectedPresetId === preset.id;
                  return (
                    <button
                      key={preset.id}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      className={`onboarding-preset-btn${selected ? ' is-selected' : ''}`}
                      onClick={() => handleSelectPreset(preset.id)}
                    >
                      <span className="onboarding-preset-name">{preset.display_name}</span>
                      <span className="onboarding-preset-meta">
                        {preset.requires_api_key
                          ? t('onboarding.step1.apiKeyTag', { defaultValue: 'API key' })
                          : t('onboarding.step1.localTag', { defaultValue: 'Local · No key' })}
                      </span>
                    </button>
                  );
                })}
                <button
                  type="button"
                  role="radio"
                  aria-checked={selectedPresetId === CUSTOM_ID}
                  className={`onboarding-preset-btn${selectedPresetId === CUSTOM_ID ? ' is-selected' : ''}`}
                  onClick={() => handleSelectPreset(CUSTOM_ID)}
                >
                  <span className="onboarding-preset-name">
                    {t('onboarding.step1.customName', { defaultValue: 'Custom' })}
                  </span>
                  <span className="onboarding-preset-meta">OpenAI-compatible</span>
                </button>
              </div>
            )}

            <div className="onboarding-more-row">
              <button
                type="button"
                className="onboarding-util-btn"
                onClick={() => setShowAllProviders((v) => !v)}
              >
                {showAllProviders
                  ? t('onboarding.step1.showFewer', { defaultValue: 'Show fewer providers' })
                  : t('onboarding.step1.showMore', {
                      defaultValue: 'More providers & custom endpoint…',
                    })}
              </button>
            </div>

            <form
              className="onboarding-panel"
              onSubmit={(e) => {
                e.preventDefault();
                void runDiscovery();
              }}
            >
              {selectedPresetId === CUSTOM_ID && (
                <div className="onboarding-field">
                  <label className="onboarding-label" htmlFor={customNameId}>
                    {t('onboarding.step1.providerNameLabel', { defaultValue: 'Provider name' })}
                  </label>
                  <input
                    id={customNameId}
                    name="providerName"
                    type="text"
                    className="onboarding-input"
                    value={customName}
                    onChange={(e) => setCustomName(e.target.value)}
                    placeholder="my-provider"
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                  />
                </div>
              )}

              {activePreset && activePreset.regional_urls.length > 0 && (
                <div className="onboarding-field">
                  <span className="onboarding-label">
                    {t('onboarding.step1.endpointRegion', { defaultValue: 'Endpoint region' })}
                  </span>
                  <div className="onboarding-region-row">
                    {activePreset.regional_urls.map((reg) => (
                      <button
                        key={reg.id}
                        type="button"
                        className={`onboarding-region-pill${baseUrl === reg.base_url ? ' is-active' : ''}`}
                        onClick={() => setBaseUrl(reg.base_url)}
                      >
                        {reg.label}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {(selectedPresetId === CUSTOM_ID || (activePreset && !activePreset.requires_api_key)) && (
                <div className="onboarding-field">
                  <label className="onboarding-label" htmlFor={baseUrlId}>
                    {t('onboarding.step1.baseUrlLabel', { defaultValue: 'Base URL' })}
                  </label>
                  <input
                    id={baseUrlId}
                    name="baseUrl"
                    type="url"
                    className="onboarding-input"
                    value={baseUrl}
                    onChange={(e) => {
                      setBaseUrl(e.target.value);
                      if (statusMsg?.kind === 'error') setStatusMsg(null);
                    }}
                    placeholder="https://api.example.com/v1"
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
              )}

              {(!activePreset || activePreset.requires_api_key) && (
                <div className="onboarding-field">
                  <div className="onboarding-label-row">
                    <label className="onboarding-label" htmlFor={apiKeyId}>
                      {t('onboarding.step1.apiKeyLabel', { defaultValue: 'API Key' })}
                    </label>
                    {activePreset?.key_url && (
                      <span className="onboarding-hint-link">{activePreset.key_url}</span>
                    )}
                  </div>
                  <div className="onboarding-input-row">
                    <div className="onboarding-input-wrap">
                      <input
                        id={apiKeyId}
                        name="apiKey"
                        type={showKey ? 'text' : 'password'}
                        className="onboarding-input"
                        value={apiKey}
                        onChange={(e) => {
                          setApiKey(e.target.value);
                          if (statusMsg?.kind === 'error') setStatusMsg(null);
                        }}
                        placeholder={
                          activePreset?.env_var_hint
                            ? `sk-... or \${${activePreset.env_var_hint}}`
                            : 'sk-...'
                        }
                        autoComplete="off"
                        autoCorrect="off"
                        autoCapitalize="none"
                        spellCheck={false}
                        aria-describedby={statusMsg ? statusId : undefined}
                        required={Boolean(activePreset?.requires_api_key)}
                      />
                      <button
                        type="button"
                        className="onboarding-eye-btn"
                        onClick={() => setShowKey((v) => !v)}
                        aria-pressed={showKey}
                        aria-label={showKey ? 'Hide API key' : 'Show API key'}
                      >
                        {showKey ? <EyeOffIcon size={14} /> : <EyeIcon size={14} />}
                      </button>
                    </div>
                    <button
                      type="submit"
                      className="onboarding-btn-secondary"
                      disabled={discovering}
                    >
                      {discovering ? (
                        <LoaderIcon size={14} className="animate-spin" />
                      ) : null}
                      <span>
                        {t('onboarding.step1.fetchModels', { defaultValue: 'Connect & fetch' })}
                      </span>
                    </button>
                  </div>
                </div>
              )}

              {activePreset && !activePreset.requires_api_key && (
                <div className="onboarding-input-row">
                  <button
                    type="submit"
                    className="onboarding-btn-secondary"
                    disabled={discovering}
                  >
                    {discovering ? <LoaderIcon size={14} className="animate-spin" /> : null}
                    <span>
                      {t('onboarding.step1.scanLocal', { defaultValue: 'Scan local models' })}
                    </span>
                  </button>
                </div>
              )}

              {statusMsg && (
                <div
                  id={statusId}
                  role="status"
                  aria-live="polite"
                  className={`onboarding-status ${statusMsg.kind === 'error' ? 'is-error' : 'is-ok'}`}
                >
                  <span>{statusMsg.text}</span>
                </div>
              )}

              {statusMsg?.kind === 'error' &&
                activePreset &&
                activePreset.recommended_models.length > 0 &&
                discoveredModels.length === 0 && (
                  <div className="onboarding-input-row">
                    <button
                      type="button"
                      className="onboarding-util-btn"
                      onClick={handleUseRecommendedFallback}
                    >
                      {t('onboarding.step1.useRecommendedFallback', {
                        defaultValue: 'Use preset recommended models instead',
                      })}
                    </button>
                  </div>
                )}

              {discoveredModels.length > 0 && (
                <div className="onboarding-field">
                  <span className="onboarding-label">
                    {t('onboarding.step1.selectModels', {
                      count: selectedModelIds.size,
                      defaultValue: `Models to enable (${selectedModelIds.size} selected)`,
                    })}
                  </span>
                  <div className="onboarding-model-list">
                    {discoveredModels.slice(0, 24).map((m) => {
                      const checked = selectedModelIds.has(m.model_id);
                      const isDefault = defaultModelId === m.model_id;
                      const ctx = formatTokensCompact(m.context_tokens);
                      return (
                        <div
                          key={m.model_id}
                          className={`onboarding-model-row${checked ? ' is-checked' : ''}`}
                          onClick={() => handleToggleModel(m.model_id)}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => handleToggleModel(m.model_id)}
                            onClick={(e) => e.stopPropagation()}
                            aria-label={m.display_name || m.model_id}
                          />
                          <div className="onboarding-model-info">
                            <span className="onboarding-model-name">
                              {m.display_name || m.suggested_key}
                            </span>
                            <span className="onboarding-model-sub">
                              {[m.model_id, ctx ? `${ctx} ctx` : null]
                                .filter(Boolean)
                                .join(' · ')}
                            </span>
                          </div>
                          {checked && (
                            <button
                              type="button"
                              className={`onboarding-default-btn${isDefault ? ' is-default' : ''}`}
                              onClick={(e) => {
                                e.stopPropagation();
                                setDefaultModelId(m.model_id);
                              }}
                            >
                              {isDefault
                                ? t('onboarding.step1.defaultBadge', { defaultValue: 'Default' })
                                : t('onboarding.step1.setDefault', { defaultValue: 'Set default' })}
                            </button>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}

              {(selectedPresetId === CUSTOM_ID ||
                (statusMsg?.kind === 'error' && discoveredModels.length === 0)) && (
                <div className="onboarding-field">
                  <label className="onboarding-label" htmlFor={manualModelIdInput}>
                    {t('onboarding.step1.manualModelLabel', {
                      defaultValue: 'Model ID (manual entry)',
                    })}
                  </label>
                  <input
                    id={manualModelIdInput}
                    name="manualModelId"
                    type="text"
                    className="onboarding-input"
                    value={manualModelId}
                    onChange={(e) => setManualModelId(e.target.value)}
                    placeholder="e.g. gpt-4o or deepseek-chat"
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                  />
                </div>
              )}
            </form>

            <div className="onboarding-footer">
              {alreadyHasProvider ? (
                <button
                  type="button"
                  className="onboarding-btn-secondary"
                  onClick={() => setStep(2)}
                >
                  {t('onboarding.step1.keepExisting', {
                    defaultValue: 'Keep existing models →',
                  })}
                </button>
              ) : (
                <span />
              )}
              <button
                type="button"
                className="onboarding-btn-primary"
                disabled={!canSaveStep1}
                onClick={() => void handleSaveProviderAndContinue()}
              >
                {savingProvider ? <LoaderIcon size={14} className="animate-spin" /> : null}
                <span>
                  {t('onboarding.step1.saveContinue', { defaultValue: 'Save & continue' })}
                </span>
                <ArrowRightIcon size={14} aria-hidden="true" />
              </button>
            </div>
          </>
        ) : (
          <>
            <div className="onboarding-header">
              <h1 className="onboarding-title">
                {t('onboarding.step2.title', { defaultValue: 'Set your comfort level' })}
              </h1>
              <p className="onboarding-subtitle">
                {t('onboarding.step2.subtitle', {
                  defaultValue:
                    'Optional defaults — you can switch permissions or open folders anytime from the chat bar.',
                })}
              </p>
            </div>

            <div className="onboarding-panel">
              <div className="onboarding-field">
                <span className="onboarding-label">
                  {t('onboarding.step2.permissionTitle', { defaultValue: 'Agent permission level' })}
                </span>
                <div
                  className="onboarding-perm-grid"
                  role="radiogroup"
                  aria-label={t('onboarding.step2.permissionTitle', {
                    defaultValue: 'Agent permission level',
                  })}
                >
                  {visiblePermissions.map((preset) => {
                    const Icon = preset.icon;
                    const selected = activePermissionId === preset.id;
                    return (
                      <button
                        key={preset.id}
                        type="button"
                        role="radio"
                        aria-checked={selected}
                        className={`onboarding-perm-card${selected ? ' is-selected' : ''}`}
                        onClick={() => {
                          if (!config) return;
                          void dispatch(
                            setPermissionLevel({
                              mode: preset.mode,
                              autoAllowUpTo: preset.auto_allow_up_to,
                              currentConfig: config,
                            }),
                          );
                        }}
                      >
                        <div className="onboarding-perm-head">
                          <span className="onboarding-perm-title">
                            <Icon size={14} aria-hidden="true" />
                            <span>
                              {t(preset.labelKey, { defaultValue: preset.name })}
                            </span>
                          </span>
                          {selected && <CheckIcon size={14} style={{ color: 'var(--accent)' }} />}
                        </div>
                        <span className="onboarding-perm-desc">
                          {t(preset.descKey, { defaultValue: preset.shortDescription })}
                        </span>
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="onboarding-field">
                <span className="onboarding-label">
                  {t('onboarding.step2.workspaceTitle', {
                    defaultValue: 'Workspace folder (optional)',
                  })}
                </span>
                <div className="onboarding-folder-row">
                  <div className="onboarding-folder-info">
                    <span className="onboarding-folder-title">
                      {openedFolderPath
                        ? t('onboarding.step2.folderReady', {
                            defaultValue: 'Workspace connected',
                          })
                        : t('onboarding.step2.noFolder', {
                            defaultValue: 'Start in General Chat, or attach a local folder',
                          })}
                    </span>
                    {openedFolderPath && (
                      <span className="onboarding-folder-path">{openedFolderPath}</span>
                    )}
                  </div>
                  <button
                    type="button"
                    className="onboarding-btn-secondary"
                    onClick={() => void handleOpenFolder()}
                  >
                    <FolderOpenIcon size={14} aria-hidden="true" />
                    <span>
                      {openedFolderPath
                        ? t('onboarding.step2.changeFolder', { defaultValue: 'Change' })
                        : t('onboarding.step2.openFolder', { defaultValue: 'Open folder…' })}
                    </span>
                  </button>
                </div>
              </div>
            </div>

            <div className="onboarding-footer">
              <button
                type="button"
                className="onboarding-btn-secondary"
                onClick={() => setStep(1)}
              >
                <ArrowLeftIcon size={14} aria-hidden="true" />
                <span>{t('onboarding.step2.back', { defaultValue: 'Back' })}</span>
              </button>
              <button
                type="button"
                className="onboarding-btn-primary"
                onClick={handleFinish}
              >
                <span>
                  {t('onboarding.step2.startChatting', { defaultValue: 'Start chatting' })}
                </span>
                <ArrowRightIcon size={14} aria-hidden="true" />
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
});
