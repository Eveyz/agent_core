import { memo, useId, useMemo } from 'react';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import type { DiscoveredModel } from '../../../features/settings/settingsSlice';
import {
  formatTokenCount,
  sourceBadgeLabel,
  type ModelFilterMode,
} from '../../../features/settings/providerUtils';
import './DiscoveredModelPicker.css';

const FILTER_TABS: ReadonlyArray<{ id: ModelFilterMode; label: string }> = [
  { id: 'chat', label: 'Chat' },
  { id: 'thinking', label: 'Thinking' },
  { id: 'vision', label: 'Vision' },
  { id: 'all', label: 'All' },
];

export interface DiscoveredModelPickerProps {
  models: DiscoveredModel[];
  selectedIds: Set<string>;
  existingIds?: Set<string>;
  onToggleId: (modelId: string) => void;
  onSelectMany?: (modelIds: string[], select: boolean) => void;
  filter: ModelFilterMode;
  onFilterChange: (f: ModelFilterMode) => void;
  query: string;
  onQueryChange: (q: string) => void;
  /** Optional default-model toggle (used by OnboardingView). */
  defaultModelId?: string;
  onSetDefaultModelId?: (modelId: string) => void;
  defaultBadgeLabel?: string;
  setDefaultLabel?: string;
}

export const DiscoveredModelPicker = memo(function DiscoveredModelPicker({
  models,
  selectedIds,
  existingIds,
  onToggleId,
  onSelectMany,
  filter,
  onFilterChange,
  query,
  onQueryChange,
  defaultModelId,
  onSetDefaultModelId,
  defaultBadgeLabel = 'Default',
  setDefaultLabel = 'Set default',
}: DiscoveredModelPickerProps) {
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

  const allShownSelected =
    primaryList.length > 0 && primaryList.every((m) => selectedIds.has(m.model_id));

  const renderRow = (m: DiscoveredModel) => {
    const checked = selectedIds.has(m.model_id);
    const alreadyAdded = existingIds?.has(m.model_id) ?? false;
    const isDefault = defaultModelId === m.model_id;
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
          aria-label={m.display_name || m.model_id}
        />
        <span className="provider-discover-main">
          <span className="provider-discover-title-row">
            <span className="provider-discover-name">{m.display_name || m.suggested_key}</span>
            {m.recommended && <span className="provider-discover-tag-accent">Recommended</span>}
            {alreadyAdded && <span className="provider-discover-tag-muted">Added</span>}
          </span>
          <span className="provider-discover-id">{m.model_id}</span>
        </span>
        <span className="provider-discover-specs">
          {(ctx || out) && (
            <span className="provider-discover-limits">
              {[ctx ? `${ctx} ctx` : null, out ? `${out} out` : null].filter(Boolean).join(' · ')}
            </span>
          )}
          <span className="provider-discover-caps">
            {m.supports_thinking && (
              <span className="provider-discover-cap">
                {m.effort_levels.length > 0
                  ? `Think (${m.effort_levels.length})`
                  : 'Thinking'}
              </span>
            )}
            {m.supports_images && <span className="provider-discover-cap">Vision</span>}
            {srcLabel && <span className="provider-discover-cap is-source">{srcLabel}</span>}
          </span>
        </span>
        {checked && onSetDefaultModelId && (
          <button
            type="button"
            className={`provider-discover-default-btn${isDefault ? ' is-default' : ''}`}
            onClick={(e) => {
              e.preventDefault();
              e.stopPropagation();
              onSetDefaultModelId(m.model_id);
            }}
          >
            {isDefault ? defaultBadgeLabel : setDefaultLabel}
          </button>
        )}
      </label>
    );
  };

  return (
    <div className="provider-discover-box">
      <div className="provider-discover-toolbar">
        <div role="search" className="provider-discover-search">
          <label htmlFor={searchId} className="visually-hidden">
            Filter fetched models
          </label>
          <SearchIcon size={13} className="provider-discover-search-icon" aria-hidden="true" />
          <input
            id={searchId}
            type="search"
            className="provider-discover-search-input"
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            placeholder={`Search ${models.length} models…`}
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
          />
        </div>

        <div className="provider-filter-pills" role="group" aria-label="Filter models by capability">
          {FILTER_TABS.map((tab) => (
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
            className="provider-discover-select-btn"
            onClick={() => {
              onSelectMany(
                primaryList.map((m) => m.model_id),
                !allShownSelected,
              );
            }}
          >
            {allShownSelected ? 'Clear shown' : 'Select shown'}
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
});
