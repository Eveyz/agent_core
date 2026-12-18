import { memo, useState, useCallback, useEffect, useMemo, useId, useRef } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import './OnboardingView.css';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import ExternalLinkIcon from 'lucide-react/dist/esm/icons/external-link.mjs';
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
import {
  discoveredModelToEntry,
  manualModelToEntry,
  pickInitialDiscoveredIds,
  resolveProviderApiKey,
  resolveProviderApiMode,
  synthesizeFallbackModels,
  uniqueProviderKey,
  type ModelFilterMode,
} from '../../features/settings/providerUtils';
import { createProject } from '../../features/project/projectSlice';
import type { AppearanceMode } from '../../features/settings/themePresets';
import { openExternalUrl } from '../../utils/openExternalUrl';
import { DiscoveredModelPicker } from '../settings/provider/DiscoveredModelPicker';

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
  const [modelFilter, setModelFilter] = useState<ModelFilterMode>('chat');
  const [modelSearchQuery, setModelSearchQuery] = useState('');
  const [statusMsg, setStatusMsg] = useState<{ kind: 'error' | 'ok'; text: string } | null>(null);
  const [savingProvider, setSavingProvider] = useState(false);

  // Step 2 workspace picker feedback
  const [openedFolderPath, setOpenedFolderPath] = useState<string | null>(null);

  const apiKeyId = useId();
  const baseUrlId = useId();
  const customNameId = useId();
  const manualModelIdInput = useId();
  const statusId = useId();
  const discoverySeqRef = useRef(0);

  useEffect(() => {
    if (presets.length === 0) {
      void dispatch(fetchProviderPresets());
    }
  }, [dispatch, presets.length]);

  useEffect(
    () => () => {
      discoverySeqRef.current += 1;
    },
    [],
  );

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
    () =>
      selectedPresetId === CUSTOM_ID
        ? null
        : presets.find((p) => p.id === selectedPresetId) ?? null,
    [presets, selectedPresetId],
  );

  // Sync baseUrl once presets hydrate asynchronously if user hasn't switched to custom.
  const presetHydratedRef = useRef(presets.length > 0);
  useEffect(() => {
    if (!presetHydratedRef.current && presets.length > 0) {
      presetHydratedRef.current = true;
      if (selectedPresetId !== CUSTOM_ID) {
        const hit = presets.find((p) => p.id === selectedPresetId);
        if (hit) {
          setBaseUrl(hit.regional_urls[0]?.base_url ?? hit.default_base_url);
        }
      }
    }
  }, [presets, selectedPresetId]);

  const handleSelectPreset = useCallback(
    (id: string) => {
      discoverySeqRef.current += 1;
      setSelectedPresetId(id);
      setDiscovering(false);
      setStatusMsg(null);
      setApiKey('');
      setShowKey(false);
      setDiscoveredModels([]);
      setSelectedModelIds(new Set());
      setDefaultModelId('');
      setModelFilter('chat');
      setModelSearchQuery('');
      setManualModelId('');
      if (id === CUSTOM_ID) {
        setBaseUrl('');
        return;
      }
      const preset = presets.find((p) => p.id === id);
      if (preset) {
        setBaseUrl(preset.regional_urls[0]?.base_url ?? preset.default_base_url);
      }
    },
    [presets],
  );

  const runDiscovery = useCallback(
    async (overrides?: { baseUrl?: string; apiKey?: string }) => {
      if (selectedPresetId !== CUSTOM_ID && !activePreset) return;
      const urlToUse = (overrides?.baseUrl ?? baseUrl).trim();
      const requiresKey = activePreset ? activePreset.requires_api_key : false;
      const keyToSend =
        activePreset && !activePreset.requires_api_key
          ? ''
          : (overrides?.apiKey ?? apiKey).trim();
      if (!urlToUse) {
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.missingBaseUrl', {
            defaultValue: 'Please enter a Base URL first.',
          }),
        });
        return;
      }
      if (requiresKey && !keyToSend) {
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.missingApiKey', {
            defaultValue: 'Please paste your API key first.',
          }),
        });
        return;
      }

      const reqSeq = ++discoverySeqRef.current;
      setDiscovering(true);
      setStatusMsg(null);
      try {
        const res = await invoke<DiscoverModelsResponse>('discover_provider_models', {
          request: {
            base_url: urlToUse,
            api_key: keyToSend,
            preset_id: activePreset?.id,
            api_mode: resolveProviderApiMode(undefined, activePreset),
            refresh_catalog: false,
          },
        });
        if (reqSeq !== discoverySeqRef.current) return;
        setDiscoveredModels(res.models);

        if (res.models.length > 0) {
          const initialIds = pickInitialDiscoveredIds(res.models);
          setSelectedModelIds(new Set(initialIds));
          setDefaultModelId(initialIds[0] ?? '');
          setStatusMsg({
            kind: 'ok',
            text: t('onboarding.step1.foundModels', {
              count: res.models.length,
              defaultValue: `Connected · found ${res.models.length} models`,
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
        if (reqSeq !== discoverySeqRef.current) return;
        const errStr = String(err);
        setStatusMsg({
          kind: 'error',
          text: t('onboarding.step1.discoveryFailed', {
            error: errStr,
            defaultValue: `Could not fetch models automatically: ${errStr}`,
          }),
        });
      } finally {
        if (reqSeq === discoverySeqRef.current) {
          setDiscovering(false);
        }
      }
    },
    [activePreset, apiKey, baseUrl, selectedPresetId, t],
  );

  // Auto-scan local Ollama / LM Studio once selected (explicitly passing empty apiKey).
  useEffect(() => {
    if (activePreset && !activePreset.requires_api_key && discoveredModels.length === 0) {
      void runDiscovery({
        baseUrl: activePreset.regional_urls[0]?.base_url ?? activePreset.default_base_url,
        apiKey: '',
      });
    }
    // Only trigger when switching to a no-key local preset
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activePreset?.id]);

  const handleUseRecommendedFallback = useCallback(() => {
    if (!activePreset || activePreset.recommended_models.length === 0) return;
    const synthesized = synthesizeFallbackModels(activePreset);
    setDiscoveredModels(synthesized);
    const initialIds = synthesized.slice(0, 3).map((m) => m.model_id);
    setSelectedModelIds(new Set(initialIds));
    setDefaultModelId(initialIds[0] ?? '');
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

  const handleSelectManyModels = useCallback((ids: string[], select: boolean) => {
    setSelectedModelIds((prev) => {
      const next = new Set(prev);
      if (select) {
        for (const id of ids) next.add(id);
      } else {
        for (const id of ids) {
          if (next.size <= 1) break;
          next.delete(id);
        }
      }
      return next;
    });
  }, []);

  useEffect(() => {
    if (selectedModelIds.size === 0) return;
    if (!defaultModelId || !selectedModelIds.has(defaultModelId)) {
      setDefaultModelId(selectedModelIds.values().next().value ?? '');
    }
  }, [defaultModelId, selectedModelIds]);

  const canSaveStep1 = useMemo(() => {
    if (savingProvider || !config) return false;
    if (selectedPresetId !== CUSTOM_ID && !activePreset) return false;
    if (!baseUrl.trim()) return false;
    if (activePreset?.requires_api_key && !apiKey.trim()) return false;
    return selectedModelIds.size > 0 || manualModelId.trim().length > 0;
  }, [activePreset, apiKey, baseUrl, config, manualModelId, savingProvider, selectedModelIds.size, selectedPresetId]);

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

      const rawName = activePreset?.id ?? (customName.trim() || 'custom');
      const providerKey = uniqueProviderKey(rawName, cleanedProviders);
      const modelsMap: Record<string, ProviderModelEntry> = {};
      let chosenDefaultKey = '';

      for (const m of discoveredModels) {
        if (!selectedModelIds.has(m.model_id)) continue;
        let entryKey = m.suggested_key || m.model_id;
        if (modelsMap[entryKey]) {
          entryKey = m.model_id;
        }
        modelsMap[entryKey] = discoveredModelToEntry(m);
        if (m.model_id === defaultModelId || !chosenDefaultKey) {
          chosenDefaultKey = entryKey;
        }
      }

      const manual = manualModelId.trim();
      if (manual) {
        const { key, entry } = manualModelToEntry(manual);
        if (!modelsMap[key]) {
          modelsMap[key] = entry;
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
        api_key: resolveProviderApiKey(apiKey, activePreset),
        preset_id: activePreset?.id,
        api_mode: (resolveProviderApiMode(undefined, activePreset) ?? 'chat_completions') as ApiMode,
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
                      <a
                        href={activePreset.key_url}
                        target="_blank"
                        rel="noreferrer"
                        className="onboarding-hint-link"
                        onClick={(e) => {
                          e.preventDefault();
                          void openExternalUrl(activePreset.key_url);
                        }}
                      >
                        <span>{t('onboarding.step1.getApiKey', { defaultValue: 'Get API key' })}</span>
                        <ExternalLinkIcon size={11} aria-hidden="true" />
                      </a>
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
                  <DiscoveredModelPicker
                    models={discoveredModels}
                    selectedIds={selectedModelIds}
                    onToggleId={handleToggleModel}
                    onSelectMany={handleSelectManyModels}
                    filter={modelFilter}
                    onFilterChange={setModelFilter}
                    query={modelSearchQuery}
                    onQueryChange={setModelSearchQuery}
                    defaultModelId={defaultModelId}
                    onSetDefaultModelId={setDefaultModelId}
                    defaultBadgeLabel={t('onboarding.step1.defaultBadge', { defaultValue: 'Default' })}
                    setDefaultLabel={t('onboarding.step1.setDefault', { defaultValue: 'Set default' })}
                  />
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
