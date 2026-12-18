import { memo, useState, useCallback, useRef, useEffect, useMemo, useId } from 'react';
import { useSelector, useStore } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { RootState } from '../../store';
import {
  switchModel,
  updateModelSettings,
  type ProviderConfig,
} from '../../features/settings/settingsSlice';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import {
  formatContextLabel,
  formatEffortLabel,
  effectiveContextTokens,
  resolveEffectiveCapabilities,
  type ModelCapabilities,
} from '../../utils/modelCapabilities';
import {
  detectBrand,
  hasSubmenuOptions,
  ModelGlyph,
  ModelSubmenu,
  resolveActiveEffortValue,
  type ModelItem,
  type ModelPatch,
} from './ModelSubmenu';

function findModelRowByKey(
  container: HTMLElement | null,
  key: string,
): HTMLButtonElement | null {
  if (!container) return null;
  const rows = container.querySelectorAll<HTMLButtonElement>('[data-model-key]');
  for (const row of rows) {
    if (row.dataset.modelKey === key) return row;
  }
  return null;
}

function parseModelKey(key: string): { providerKey: string; entryKey: string } | null {
  const slash = key.indexOf('/');
  if (slash < 0) return null;
  return { providerKey: key.slice(0, slash), entryKey: key.slice(slash + 1) };
}

function cleanShortModelName(displayName: string | undefined, modelKey: string): string {
  const raw = (displayName?.trim() || modelKey).trim();
  if (!raw.includes('/')) return raw;
  const parts = raw.split('/').map((p) => p.trim()).filter(Boolean);
  return parts[parts.length - 1] || raw;
}

function buildItems(
  providers: Record<string, ProviderConfig>,
  backendCapsMap: Record<string, ModelCapabilities>,
): Map<string, ModelItem[]> {
  const map = new Map<string, ModelItem[]>();
  Object.entries(providers).forEach(([providerKey, provider]) => {
    const items: ModelItem[] = [];
    Object.entries(provider.models).forEach(([modelKey, entry]) => {
      const compositeKey = `${providerKey}/${modelKey}`;
      const caps = resolveEffectiveCapabilities(
        entry.model_id,
        entry,
        backendCapsMap[compositeKey] ?? null,
      );
      const contextTokens = effectiveContextTokens(
        entry.model_id,
        entry.max_context_tokens,
        provider.max_context_tokens,
      );
      items.push({
        key: compositeKey,
        shortName: cleanShortModelName(entry.display_name, modelKey),
        fullName: entry.display_name || modelKey,
        providerKey,
        providerName: provider.name || providerKey,
        modelId: entry.model_id,
        entry,
        providerDefaultContext: provider.max_context_tokens,
        caps,
        contextTokens,
        brand: detectBrand(providerKey, entry.model_id || modelKey, provider.base_url || ''),
      });
    });
    if (items.length > 0) {
      map.set(provider.name || providerKey, items);
    }
  });
  return map;
}

export const ModelSelector = memo(function ModelSelector({
  currentModel,
}: {
  currentModel: string;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const providers = useSelector((state: RootState) => state.settings.config?.providers);
  const defaultModel = useSelector((state: RootState) => state.settings.config?.default_model ?? '');
  const backendCapsMap = useSelector((state: RootState) => state.settings.modelCapabilities);
  const [search, setSearch] = useState('');
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [submenuOffsetBottom, setSubmenuOffsetBottom] = useState<number>(0);

  const listRef = useRef<HTMLDivElement>(null);
  const submenuRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const hoverTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const triggerId = useId();
  const menuId = useId();

  const clearTransientState = useCallback(() => {
    setSearch('');
    setHoveredKey(null);
    if (hoverTimer.current) {
      clearTimeout(hoverTimer.current);
      hoverTimer.current = null;
    }
  }, []);

  const {
    open,
    setOpen,
    close: closeMenu,
    wrapRef: dropdownRef,
    triggerRef,
    handleMenuKeyDown: baseMenuKeyDown,
  } = useDropdownMenu({
    onClose: clearTransientState,
    itemSelector: '.model-dropdown-item',
    closeOnEscape: false,
  });

  const effortLabel = useCallback(
    (level: string) =>
      t(`chat.modelSelector.effortLevels.${level.toLowerCase()}`, {
        defaultValue: formatEffortLabel(level),
      }),
    [t],
  );

  const groupedModels = useMemo(() => {
    if (!providers) return new Map<string, ModelItem[]>();
    return buildItems(providers, backendCapsMap);
  }, [backendCapsMap, providers]);

  const flatItems = useMemo(() => {
    const all: ModelItem[] = [];
    groupedModels.forEach((models) => all.push(...models));
    return all;
  }, [groupedModels]);

  const filteredGroups = useMemo(() => {
    if (!search.trim()) return groupedModels;
    const q = search.toLowerCase();
    const result = new Map<string, ModelItem[]>();
    groupedModels.forEach((models, provider) => {
      const matched = models.filter(
        (m) =>
          m.shortName.toLowerCase().includes(q) ||
          m.fullName.toLowerCase().includes(q) ||
          m.modelId.toLowerCase().includes(q) ||
          m.providerName.toLowerCase().includes(q),
      );
      if (matched.length > 0) result.set(provider, matched);
    });
    return result;
  }, [groupedModels, search]);

  const currentKey = currentModel || defaultModel || '';
  const currentItem = flatItems.find((m) => m.key === currentKey) ?? null;
  const currentDisplay = currentItem
    ? currentItem.shortName
    : cleanShortModelName(undefined, currentKey) || t('chat.modelSelector.selectModel');
  const currentEffortValue = currentItem ? resolveActiveEffortValue(currentItem) : null;
  const currentEffortText = currentEffortValue ? effortLabel(currentEffortValue) : null;

  const hoveredItem = hoveredKey
    ? flatItems.find((m) => m.key === hoveredKey) ?? null
    : null;
  const showFlyout = Boolean(hoveredItem && hasSubmenuOptions(hoveredItem));
  const showSearch = flatItems.length > 6;
  const showProviderHeaders = filteredGroups.size > 1;

  useEffect(() => {
    return () => {
      if (hoverTimer.current) clearTimeout(hoverTimer.current);
    };
  }, []);

  const alignFlyoutToRow = useCallback((rowEl: HTMLElement | null) => {
    const shell = dropdownRef.current?.querySelector<HTMLElement>('.model-dropdown');
    if (!rowEl || !shell) {
      setSubmenuOffsetBottom(0);
      return;
    }
    const shellRect = shell.getBoundingClientRect();
    const rowRect = rowEl.getBoundingClientRect();
    const distFromBottom = Math.max(0, Math.round(shellRect.bottom - rowRect.bottom));
    setSubmenuOffsetBottom(Math.min(distFromBottom, Math.max(0, shellRect.height - 140)));
  }, [dropdownRef]);

  // On open, preview the active model's Thinking effort submenu automatically if applicable.
  const openMenu = useCallback(() => {
    setOpen(true);
    if (currentItem && hasSubmenuOptions(currentItem)) {
      setHoveredKey(currentItem.key);
      requestAnimationFrame(() => {
        const activeRow = findModelRowByKey(listRef.current, currentItem.key);
        alignFlyoutToRow(activeRow);
      });
    } else {
      setHoveredKey(null);
      setSubmenuOffsetBottom(0);
    }
  }, [alignFlyoutToRow, currentItem, setOpen]);

  const handleSelect = useCallback(
    (key: string) => {
      closeMenu(true);
      const currentConfig = store.getState().settings.config;
      if (currentConfig) {
        dispatch(switchModel({ modelKey: key, currentConfig }));
      }
    },
    [closeMenu, dispatch, store],
  );

  const handleHoverEnter = useCallback(
    (key: string, rowEl: HTMLElement) => {
      if (hoverTimer.current) clearTimeout(hoverTimer.current);
      hoverTimer.current = setTimeout(() => {
        setHoveredKey(key);
        alignFlyoutToRow(rowEl);
      }, 90);
    },
    [alignFlyoutToRow],
  );

  const handleHoverLeaveList = useCallback(() => {
    if (hoverTimer.current) clearTimeout(hoverTimer.current);
    hoverTimer.current = setTimeout(() => setHoveredKey(null), 220);
  }, []);

  const handleSubmenuEnter = useCallback(() => {
    if (hoverTimer.current) clearTimeout(hoverTimer.current);
  }, []);

  const handlePatch = useCallback(
    (modelKey: string, patch: ModelPatch, shouldClose: boolean) => {
      const currentConfig = store.getState().settings.config;
      if (!currentConfig) return;
      const parsed = parseModelKey(modelKey);
      if (!parsed) return;
      dispatch(
        updateModelSettings({
          modelKey,
          patch,
          currentConfig,
          alsoSwitch: modelKey !== currentConfig.default_model,
        }),
      );
      if (shouldClose) {
        closeMenu(true);
      }
    },
    [closeMenu, dispatch, store],
  );

  const handleTriggerKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        if (!open) openMenu();
        requestAnimationFrame(() => {
          const first = listRef.current?.querySelector<HTMLButtonElement>('.model-dropdown-item');
          first?.focus({ preventScroll: true });
        });
      } else if (e.key === 'Escape' && open) {
        e.preventDefault();
        closeMenu(false);
      }
    },
    [closeMenu, open, openMenu],
  );

  const handleListKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (document.activeElement === searchInputRef.current) {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          closeMenu(true);
        } else if (e.key === 'ArrowDown') {
          e.preventDefault();
          listRef.current?.querySelector<HTMLButtonElement>('.model-dropdown-item')?.focus({
            preventScroll: true,
          });
        }
        return;
      }
      if (e.key === 'ArrowRight') {
        const activeRow = document.activeElement as HTMLElement | null;
        const key = activeRow?.dataset.modelKey;
        if (key && activeRow) {
          const item = flatItems.find((m) => m.key === key);
          if (item && hasSubmenuOptions(item)) {
            e.preventDefault();
            setHoveredKey(key);
            alignFlyoutToRow(activeRow);
            requestAnimationFrame(() => {
              const checked = submenuRef.current?.querySelector<HTMLButtonElement>(
                '[role="menuitemradio"][aria-checked="true"]',
              );
              const first = submenuRef.current?.querySelector<HTMLButtonElement>(
                '[role="menuitemradio"]',
              );
              (checked ?? first)?.focus({ preventScroll: true });
            });
          }
        }
        return;
      }
      baseMenuKeyDown(e, listRef);
    },
    [alignFlyoutToRow, baseMenuKeyDown, closeMenu, flatItems],
  );

  const handleCloseSubmenuToRow = useCallback(() => {
    const key = hoveredKey;
    setHoveredKey(null);
    if (key) {
      findModelRowByKey(listRef.current, key)?.focus({ preventScroll: true });
    }
  }, [hoveredKey]);

  // Native document Escape handler guarantees Escape works even when focus is on
  // non-focusable menu chrome, and stops propagation before window-level approval/modal handlers.
  useEffect(() => {
    if (!open) return;
    const onDocumentKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      if (submenuRef.current?.contains(document.activeElement)) {
        handleCloseSubmenuToRow();
      } else {
        closeMenu(true);
      }
    };
    document.addEventListener('keydown', onDocumentKeyDown);
    return () => document.removeEventListener('keydown', onDocumentKeyDown);
  }, [closeMenu, handleCloseSubmenuToRow, open]);

  const triggerTooltip = currentItem
    ? `${currentItem.modelId} (${currentItem.providerName}) · ${formatContextLabel(currentItem.contextTokens)}${currentEffortText ? ` · ${currentEffortText}` : ''}`
    : currentDisplay;

  return (
    <div className="model-selector-wrapper" ref={dropdownRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`model-selector${open ? ' is-open' : ''}`}
        onClick={() => {
          if (open) closeMenu(false);
          else openMenu();
        }}
        onKeyDown={handleTriggerKeyDown}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        title={triggerTooltip}
      >
        <ModelGlyph brand={currentItem?.brand ?? 'generic'} />
        <span className="model-selector-name">{currentDisplay}</span>
        {currentEffortText && (
          <span className="model-selector-effort">{currentEffortText}</span>
        )}
        <ChevronDownIcon size={13} className={`model-selector-chevron${open ? ' open' : ''}`} />
      </button>

      {open && (
        <div className="model-dropdown-shell" onKeyDown={handleListKeyDown}>
          <div
            id={menuId}
            className="model-dropdown"
            role="menu"
            aria-labelledby={triggerId}
          >
            <div className="model-dropdown-top">
              <span className="model-dropdown-title">
                {t('chat.modelSelector.title', { defaultValue: 'Model' })}
              </span>
              {showSearch && (
                <div className="model-dropdown-search">
                  <SearchIcon size={12} />
                  <input
                    ref={searchInputRef}
                    className="model-dropdown-search-input"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    placeholder={t('chat.modelSelector.searchPlaceholder')}
                  />
                </div>
              )}
            </div>

            <div
              ref={listRef}
              className="model-dropdown-list"
              onMouseLeave={handleHoverLeaveList}
            >
              {filteredGroups.size === 0 && (
                <div className="model-dropdown-empty">{t('chat.modelSelector.noModels')}</div>
              )}

              {Array.from(filteredGroups.entries()).map(([provider, models]) => (
                <div key={provider} className="model-dropdown-group">
                  {showProviderHeaders && (
                    <div className="model-dropdown-group-header">
                      <span>{provider}</span>
                    </div>
                  )}
                  {models.map((model) => {
                    const hasSubmenu = hasSubmenuOptions(model);
                    const effortVal = resolveActiveEffortValue(model);
                    const inlineEffort = effortVal ? effortLabel(effortVal) : null;
                    const isSelected = model.key === currentKey;
                    const isHovered = hoveredKey === model.key;
                    return (
                      <button
                        key={model.key}
                        type="button"
                        role="menuitemradio"
                        aria-checked={isSelected}
                        aria-haspopup={hasSubmenu ? 'menu' : undefined}
                        aria-expanded={hasSubmenu ? isHovered : undefined}
                        data-model-key={model.key}
                        className={`model-dropdown-item${isSelected ? ' selected' : ''}${isHovered ? ' hovered' : ''}`}
                        onClick={() => handleSelect(model.key)}
                        onMouseEnter={(e) => handleHoverEnter(model.key, e.currentTarget)}
                        onFocus={(e) => {
                          if (hasSubmenu) {
                            setHoveredKey(model.key);
                            alignFlyoutToRow(e.currentTarget);
                          }
                        }}
                      >
                        <span className="model-dropdown-item-leading">
                          <ModelGlyph brand={model.brand} />
                          <span className="model-dropdown-item-key">{model.shortName}</span>
                          {inlineEffort && (
                            <span className="model-dropdown-item-effort">{inlineEffort}</span>
                          )}
                        </span>
                        <span className="model-dropdown-item-trailing">
                          <span className="model-context-pill">
                            {formatContextLabel(model.contextTokens)}
                          </span>
                          {isSelected && (
                            <CheckIcon size={13} className="model-dropdown-item-check" />
                          )}
                          {hasSubmenu && (
                            <ChevronRightIcon size={13} className="model-dropdown-item-chevron" />
                          )}
                        </span>
                      </button>
                    );
                  })}
                </div>
              ))}
            </div>
          </div>

          {showFlyout && hoveredItem && (
            <div
              className="model-submenu-flyout"
              style={{ marginBottom: `${submenuOffsetBottom}px` }}
              onMouseEnter={handleSubmenuEnter}
              onMouseLeave={handleHoverLeaveList}
            >
              <ModelSubmenu
                item={hoveredItem}
                submenuRef={submenuRef}
                onCloseSubmenu={handleCloseSubmenuToRow}
                onPatch={handlePatch}
              />
            </div>
          )}
        </div>
      )}
    </div>
  );
});
