import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import ServerIcon from 'lucide-react/dist/esm/icons/server.mjs';
import type { AppConfig } from '../../features/settings/settingsSlice';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';

export interface ModelPickerPopoverProps {
  config: AppConfig | null;
  value: string;
  onChange: (modelKey: string) => void;
  defaultOptionLabel?: string;
  isMissing?: boolean;
  fullWidth?: boolean;
  placement?: 'down' | 'up';
  ariaLabel?: string;
}

export const ModelPickerPopover = memo(function ModelPickerPopover({
  config,
  value,
  onChange,
  defaultOptionLabel = 'Default Model',
  isMissing = false,
  fullWidth = false,
  placement = 'up',
  ariaLabel = 'Select model',
}: ModelPickerPopoverProps) {
  const [search, setSearch] = useState('');
  const searchInputRef = useRef<HTMLInputElement>(null);
  const triggerId = useId();
  const menuId = useId();

  const clearSearch = useCallback(() => setSearch(''), []);
  const {
    open,
    close,
    toggle,
    wrapRef,
    triggerRef,
    menuRef,
    handleTriggerKeyDown,
    handleMenuKeyDown,
  } = useDropdownMenu({
    onClose: clearSearch,
    itemSelector: '[role="menuitemradio"]',
    closeOnFocusOut: true,
  });

  useEffect(() => {
    if (!open) return;
    const raf = requestAnimationFrame(() =>
      searchInputRef.current?.focus({ preventScroll: true }),
    );
    return () => cancelAnimationFrame(raf);
  }, [open]);

  const groupedModels = useMemo(() => {
    const map = new Map<string, Array<{ key: string; displayName: string; providerKey: string }>>();
    if (!config?.providers) return map;
    for (const [providerKey, provider] of Object.entries(config.providers)) {
      const items: Array<{ key: string; displayName: string; providerKey: string }> = [];
      for (const modelKey of Object.keys(provider.models ?? {})) {
        items.push({
          key: `${providerKey}/${modelKey}`,
          displayName: modelKey,
          providerKey,
        });
      }
      if (items.length > 0) {
        map.set(provider.name || providerKey, items);
      }
    }
    return map;
  }, [config]);

  const filteredGroups = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return groupedModels;
    const result = new Map<
      string,
      Array<{ key: string; displayName: string; providerKey: string }>
    >();
    groupedModels.forEach((models, providerName) => {
      const matched = models.filter(
        (m) =>
          m.displayName.toLowerCase().includes(q) ||
          m.key.toLowerCase().includes(q) ||
          providerName.toLowerCase().includes(q),
      );
      if (matched.length > 0) result.set(providerName, matched);
    });
    return result;
  }, [groupedModels, search]);

  const handleSelect = useCallback(
    (key: string) => {
      close(true);
      onChange(key);
    },
    [close, onChange],
  );

  const displayLabel = useMemo(() => {
    if (!value) return defaultOptionLabel;
    if (isMissing) return `Missing: ${value}`;
    if (fullWidth) return value;
    const slash = value.indexOf('/');
    return slash >= 0 ? value.slice(slash + 1) : value;
  }, [defaultOptionLabel, fullWidth, isMissing, value]);

  const onMenuKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (document.activeElement === searchInputRef.current) {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          close(true);
          return;
        }
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          menuRef.current?.querySelector<HTMLElement>('[role="menuitemradio"]')?.focus({
            preventScroll: true,
          });
        }
        return;
      }
      handleMenuKeyDown(e);
    },
    [close, handleMenuKeyDown, menuRef],
  );

  const dropdownContent = (
    <>
      <div className="model-dropdown-search" style={{ maxWidth: 'none', margin: '6px 8px' }}>
        <SearchIcon size={14} aria-hidden="true" />
        <input
          ref={searchInputRef}
          type="text"
          className="model-dropdown-search-input"
          placeholder="Search models..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      </div>

      <div className="model-dropdown-list">
        <button
          type="button"
          role="menuitemradio"
          aria-checked={!value}
          onClick={() => handleSelect('')}
          className={`model-dropdown-item${!value ? ' selected' : ''}`}
        >
          <span className="model-dropdown-item-key">{defaultOptionLabel}</span>
          {!value && <CheckIcon size={14} className="model-dropdown-item-check" />}
        </button>

        {Array.from(filteredGroups.entries()).map(([providerName, models]) => (
          <div key={providerName} className="model-dropdown-group">
            <div className="model-dropdown-group-header">
              <ServerIcon size={12} aria-hidden="true" />
              <span>{providerName}</span>
            </div>
            {models.map((m) => {
              const isSelected = value === m.key;
              return (
                <button
                  key={m.key}
                  type="button"
                  role="menuitemradio"
                  aria-checked={isSelected}
                  className={`model-dropdown-item${isSelected ? ' selected' : ''}`}
                  onClick={() => handleSelect(m.key)}
                >
                  <span className="model-dropdown-item-key">{m.displayName}</span>
                  {isSelected && (
                    <CheckIcon size={14} className="model-dropdown-item-check" />
                  )}
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </>
  );

  return (
    <div
      ref={wrapRef}
      className="model-selector-wrapper"
      style={fullWidth ? { position: 'relative', width: '100%' } : undefined}
    >
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`model-selector${open ? ' is-open' : ''}`}
        onClick={toggle}
        onKeyDown={handleTriggerKeyDown}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        aria-label={ariaLabel}
        style={
          fullWidth
            ? {
                width: '100%',
                justifyContent: 'space-between',
                padding: '6px 10px',
                borderColor: isMissing ? 'var(--danger, #ef4444)' : undefined,
              }
            : undefined
        }
      >
        <span
          className="model-selector-name"
          style={isMissing ? { color: 'var(--danger, #ef4444)' } : undefined}
        >
          {displayLabel}
        </span>
        <ChevronDownIcon size={12} className={`model-selector-chevron${open ? ' open' : ''}`} />
      </button>

      {open &&
        (placement === 'down' ? (
          <div
            id={menuId}
            ref={menuRef}
            role="menu"
            aria-labelledby={triggerId}
            onKeyDown={onMenuKeyDown}
            className="model-dropdown"
            style={{
              position: 'absolute',
              bottom: 'auto',
              top: 'calc(100% + 6px)',
              width: '100%',
              zIndex: 101,
            }}
          >
            {dropdownContent}
          </div>
        ) : (
          <div
            id={menuId}
            ref={menuRef}
            role="menu"
            aria-labelledby={triggerId}
            onKeyDown={onMenuKeyDown}
            className="model-dropdown-shell"
            style={{ zIndex: 101 }}
          >
            <div className="model-dropdown">{dropdownContent}</div>
          </div>
        ))}
    </div>
  );
});
