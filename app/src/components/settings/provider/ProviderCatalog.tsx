import { memo, useMemo } from 'react';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import ServerIcon from 'lucide-react/dist/esm/icons/server.mjs';
import type { ProviderPresetInfo } from '../../../features/settings/settingsSlice';
import {
  categoryHeading,
  providerMonogram,
} from '../../../features/settings/providerUtils';

const CATEGORY_ORDER: ReadonlyArray<ProviderPresetInfo['category']> = [
  'official',
  'aggregator',
  'china',
  'local',
];

export const ProviderCatalog = memo(function ProviderCatalog({
  presets,
  configuredPresetIds,
  onSelectPreset,
  onAddCustom,
  onBack,
}: {
  presets: ProviderPresetInfo[];
  configuredPresetIds: Set<string>;
  onSelectPreset: (preset: ProviderPresetInfo) => void;
  onAddCustom: () => void;
  onBack: () => void;
}) {
  const groupedCatalog = useMemo(
    () =>
      CATEGORY_ORDER.map((cat) => ({
        category: cat,
        label: categoryHeading(cat),
        items: presets.filter((p) => p.category === cat),
      })).filter((g) => g.items.length > 0),
    [presets],
  );

  return (
    <div className="provider-catalog-view">
      <div className="provider-editor-header">
        <button type="button" className="provider-back-btn" onClick={onBack}>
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
                  onClick={() => onSelectPreset(preset)}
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
          onClick={onAddCustom}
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
  );
});
