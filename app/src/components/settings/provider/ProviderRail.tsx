import { memo, useId } from 'react';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import StarIcon from 'lucide-react/dist/esm/icons/star.mjs';
import type {
  ProviderConfig,
  ProviderPresetInfo,
} from '../../../features/settings/settingsSlice';
import {
  extractHost,
  providerMonogram,
} from '../../../features/settings/providerUtils';

export type ProviderRightPaneView =
  | { kind: 'detail' }
  | { kind: 'catalog' }
  | { kind: 'quick-connect'; preset: ProviderPresetInfo }
  | { kind: 'edit-form'; editKey: string | null; appendBlankModel: boolean };

export interface ProviderRailProps {
  totalCount: number;
  filteredProviders: Array<[string, ProviderConfig]>;
  unconfiguredPresets: ProviderPresetInfo[];
  activeProviderKey: string | null;
  defaultProviderKey: string | null;
  rightView: ProviderRightPaneView;
  searchQuery: string;
  onSearchQueryChange: (q: string) => void;
  onSelectProvider: (providerKey: string) => void;
  onOpenCatalog: () => void;
  onQuickConnect: (preset: ProviderPresetInfo) => void;
  onAddCustom: () => void;
}

export const ProviderRail = memo(function ProviderRail({
  totalCount,
  filteredProviders,
  unconfiguredPresets,
  activeProviderKey,
  defaultProviderKey,
  rightView,
  searchQuery,
  onSearchQueryChange,
  onSelectProvider,
  onOpenCatalog,
  onQuickConnect,
  onAddCustom,
}: ProviderRailProps) {
  const searchInputId = useId();

  return (
    <aside className="provider-rail" aria-label="Model providers">
      <div className="provider-rail-top">
        <div className="provider-rail-title-row">
          <span className="provider-rail-heading">
            Providers <span className="provider-rail-total">{totalCount}</span>
          </span>
          <button
            type="button"
            className="provider-rail-add-btn"
            onClick={onOpenCatalog}
            title="Add provider"
          >
            <PlusIcon size={13} />
            <span>Add</span>
          </button>
        </div>

        <div role="search" className="provider-rail-search">
          <label htmlFor={searchInputId} className="visually-hidden">
            Filter providers and models
          </label>
          <SearchIcon size={13} className="provider-rail-search-icon" aria-hidden="true" />
          <input
            id={searchInputId}
            type="search"
            className="provider-rail-search-input"
            value={searchQuery}
            onChange={(e) => onSearchQueryChange(e.target.value)}
            placeholder="Filter providers or models…"
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
          />
        </div>
      </div>

      <div className="provider-rail-list">
        {filteredProviders.length > 0 && (
          <div className="provider-rail-section-label">Configured</div>
        )}

        {filteredProviders.length === 0 && unconfiguredPresets.length === 0 ? (
          <div className="provider-rail-empty">
            {totalCount === 0 ? 'No providers yet' : 'No matches'}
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
                onClick={() => onSelectProvider(providerKey)}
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
                  onClick={() => onQuickConnect(preset)}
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
          onClick={onAddCustom}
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
  );
});
