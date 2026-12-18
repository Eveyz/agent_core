import { useCallback, useEffect, useMemo, useState } from 'react';
import { useSelector } from 'react-redux';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import ServerIcon from 'lucide-react/dist/esm/icons/server.mjs';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { RootState } from '../../store';
import {
  deleteProvider,
  fetchProviderPresets,
  type ProviderPresetInfo,
} from '../../features/settings/settingsSlice';
import { matchPresetForProvider } from '../../features/settings/providerUtils';
import { useConfirmDialog } from '../ui/DialogManager';
import { shortModelLabel } from '../agents/agentIdentity';
import { ProviderRail, type ProviderRightPaneView } from './provider/ProviderRail';
import { ProviderCatalog } from './provider/ProviderCatalog';
import { QuickConnectView } from './provider/QuickConnectView';
import { ProviderForm } from './provider/ProviderForm';
import { ProviderDetail } from './provider/ProviderDetail';

export default function ProviderTab() {
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const presets = useSelector((state: RootState) => state.settings.providerPresets);
  const backendCapsMap = useSelector((state: RootState) => state.settings.modelCapabilities);

  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [rightView, setRightView] = useState<ProviderRightPaneView>({ kind: 'detail' });
  const [searchQuery, setSearchQuery] = useState('');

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

  const configuredPresetIds = useMemo(() => {
    const ids = new Set<string>();
    for (const [, provider] of providerEntries) {
      const matched = matchPresetForProvider(provider, presets);
      if (matched) ids.add(matched.id);
    }
    return ids;
  }, [presets, providerEntries]);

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

  const handleSelectProvider = useCallback((providerKey: string) => {
    setSelectedKey(providerKey);
    setRightView({ kind: 'detail' });
  }, []);

  const handleOpenCatalog = useCallback(() => {
    setRightView({ kind: 'catalog' });
  }, []);

  const handleQuickConnect = useCallback((preset: ProviderPresetInfo) => {
    setRightView({ kind: 'quick-connect', preset });
  }, []);

  const handleAddCustom = useCallback(() => {
    setRightView({ kind: 'edit-form', editKey: null, appendBlankModel: false });
  }, []);

  const handleSaved = useCallback((savedKey: string) => {
    setSelectedKey(savedKey);
    setRightView({ kind: 'detail' });
  }, []);

  const handleBackToDetail = useCallback(() => {
    setRightView({ kind: 'detail' });
  }, []);

  const handleEditActive = useCallback(
    (appendBlankModel: boolean) => {
      if (!activeProviderKey) return;
      setRightView({ kind: 'edit-form', editKey: activeProviderKey, appendBlankModel });
    },
    [activeProviderKey],
  );

  const handleDeleteProvider = useCallback(
    async (key: string) => {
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
    },
    [config, confirm, dispatch, providerEntries, selectedKey],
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
      <ProviderRail
        totalCount={providerEntries.length}
        filteredProviders={filteredProviders}
        unconfiguredPresets={unconfiguredPresets}
        activeProviderKey={activeProviderKey}
        defaultProviderKey={defaultProviderKey}
        rightView={rightView}
        searchQuery={searchQuery}
        onSearchQueryChange={setSearchQuery}
        onSelectProvider={handleSelectProvider}
        onOpenCatalog={handleOpenCatalog}
        onQuickConnect={handleQuickConnect}
        onAddCustom={handleAddCustom}
      />

      <section className="provider-inspector" aria-label="Provider details">
        {rightView.kind === 'catalog' ? (
          <ProviderCatalog
            presets={presets}
            configuredPresetIds={configuredPresetIds}
            onSelectPreset={handleQuickConnect}
            onAddCustom={handleAddCustom}
            onBack={handleBackToDetail}
          />
        ) : rightView.kind === 'quick-connect' ? (
          <QuickConnectView
            preset={rightView.preset}
            existingProviders={config.providers}
            onSaved={handleSaved}
            onCancel={handleBackToDetail}
          />
        ) : rightView.kind === 'edit-form' ? (
          <ProviderForm
            editKey={rightView.editKey}
            appendBlankModel={rightView.appendBlankModel}
            onSaved={handleSaved}
            onCancel={handleBackToDetail}
          />
        ) : !activeProvider || !activeProviderKey ? (
          <div className="provider-inspector-empty">
            <ServerIcon size={24} className="provider-empty-icon" />
            <h4>No provider configured</h4>
            <p>Connect OpenAI, Anthropic, Gemini, OpenRouter, DeepSeek, local Ollama, or a custom endpoint.</p>
            <button
              type="button"
              className="btn-primary"
              onClick={handleOpenCatalog}
            >
              <PlusIcon size={14} /> Add Provider
            </button>
          </div>
        ) : (
          <ProviderDetail
            config={config}
            providerKey={activeProviderKey}
            provider={activeProvider}
            matchedPreset={activeMatchedPreset}
            defaultModel={defaultModel}
            isDefaultHost={activeProviderKey === defaultProviderKey}
            normalizedQuery={normalizedQuery}
            backendCapsMap={backendCapsMap}
            onEdit={handleEditActive}
            onDelete={(k) => void handleDeleteProvider(k)}
          />
        )}
      </section>

      {dialogElement}
    </div>
  );
}
