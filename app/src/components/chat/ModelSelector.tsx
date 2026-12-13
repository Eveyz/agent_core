import { memo, useState, useCallback, useRef, useEffect, useMemo, useId } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { RootState } from '../../store';
import {
  switchModel,
  updateModelSettings,
  type ProviderModelEntry,
  type AppConfig,
} from '../../features/settings/settingsSlice';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import {
  FALLBACK_EFFORT_LEVELS,
  formatContextLabel,
  formatEffortLabel,
  effectiveContextTokens,
  resolveEffectiveCapabilities,
  type ModelCapabilities,
} from '../../utils/modelCapabilities';

type BrandFamily =
  | 'google'
  | 'anthropic'
  | 'openai'
  | 'deepseek'
  | 'nvidia'
  | 'qwen'
  | 'meta'
  | 'local'
  | 'generic';

interface ModelItem {
  key: string;
  shortName: string;
  fullName: string;
  providerKey: string;
  providerName: string;
  modelId: string;
  entry: ProviderModelEntry;
  providerDefaultContext: number;
  caps: ModelCapabilities;
  contextTokens: number;
  brand: BrandFamily;
}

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

function detectBrand(providerKey: string, modelId: string, baseUrl: string): BrandFamily {
  const hay = `${providerKey} ${modelId} ${baseUrl}`.toLowerCase();
  if (hay.includes('gemini') || hay.includes('google') || hay.includes('generativelanguage')) {
    return 'google';
  }
  if (hay.includes('claude') || hay.includes('anthropic')) return 'anthropic';
  if (
    hay.includes('openai') ||
    /\bgpt[-_ ]/.test(hay) ||
    /\bo[134](?:[-_ ]|$)/.test(hay) ||
    hay.includes('chatgpt')
  ) {
    return 'openai';
  }
  if (hay.includes('deepseek')) return 'deepseek';
  if (hay.includes('nvidia') || hay.includes('nemotron')) return 'nvidia';
  if (hay.includes('qwen') || hay.includes('dashscope') || hay.includes('alibaba')) return 'qwen';
  if (hay.includes('llama') || hay.includes('meta-llama')) return 'meta';
  if (hay.includes('ollama') || hay.includes('lmstudio') || hay.includes('localhost')) return 'local';
  return 'generic';
}

function ModelGlyph({ brand }: { brand: BrandFamily }) {
  const gradId = useId();
  if (brand === 'google') {
    return (
      <svg className="model-brand-glyph brand-google" width="15" height="15" viewBox="0 0 24 24" aria-hidden="true">
        <defs>
          <linearGradient id={gradId} x1="0%" y1="0%" x2="100%" y2="100%">
            <stop offset="0%" stopColor="#4285F4" />
            <stop offset="50%" stopColor="#9B72CB" />
            <stop offset="100%" stopColor="#D96570" />
          </linearGradient>
        </defs>
        <path
          fill={`url(#${gradId})`}
          d="M12 2.5C12.9 7.8 16.2 11.1 21.5 12C16.2 12.9 12.9 16.2 12 21.5C11.1 16.2 7.8 12.9 2.5 12C7.8 11.1 11.1 7.8 12 2.5Z"
        />
      </svg>
    );
  }
  if (brand === 'anthropic') {
    return (
      <svg className="model-brand-glyph brand-anthropic" width="15" height="15" viewBox="0 0 24 24" aria-hidden="true">
        <g stroke="#D97757" strokeWidth="2.1" strokeLinecap="round">
          <line x1="12" y1="3" x2="12" y2="21" />
          <line x1="3" y1="12" x2="21" y2="12" />
          <line x1="5.6" y1="5.6" x2="18.4" y2="18.4" />
          <line x1="18.4" y1="5.6" x2="5.6" y2="18.4" />
        </g>
      </svg>
    );
  }
  const colorMap: Record<Exclude<BrandFamily, 'google' | 'anthropic'>, string> = {
    openai: 'currentColor',
    deepseek: '#4F7DF3',
    nvidia: '#76B900',
    qwen: '#7C5CFF',
    meta: '#0EA5E9',
    local: 'var(--text-dim)',
    generic: 'var(--accent)',
  };
  const fill = colorMap[brand];
  return (
    <svg className={`model-brand-glyph brand-${brand}`} width="14" height="14" viewBox="0 0 24 24" aria-hidden="true">
      <path
        fill={fill}
        d="M12 3.2C12.8 8.0 16.0 11.2 20.8 12C16.0 12.8 12.8 16.0 12 20.8C11.2 16.0 8.0 12.8 3.2 12C8.0 11.2 11.2 8.0 12 3.2Z"
      />
    </svg>
  );
}

function getEffectiveEffortLevels(item: ModelItem): string[] {
  if (item.caps.effort_levels.length > 0) return item.caps.effort_levels;
  if (!item.caps.known) return FALLBACK_EFFORT_LEVELS;
  return [];
}

function supportsThinkingControl(item: ModelItem): boolean {
  return (
    item.caps.supports_thinking ||
    !item.caps.known ||
    item.caps.effort_levels.length > 0 ||
    Boolean(item.entry.thinking_enabled) ||
    Boolean(item.entry.reasoning_effort)
  );
}

function resolveActiveEffortValue(item: ModelItem): string | null {
  if (!supportsThinkingControl(item)) return null;
  const levels = getEffectiveEffortLevels(item);
  const effort = item.entry.reasoning_effort?.trim().toLowerCase();
  if (effort && effort !== 'off') return effort;
  if (item.entry.thinking_enabled) {
    if (levels.length > 0) {
      return levels.includes('medium') ? 'medium' : levels[0].toLowerCase();
    }
    return 'on';
  }
  if (item.caps.always_thinking) {
    if (levels.length > 0) {
      return levels.includes('medium') ? 'medium' : levels[0].toLowerCase();
    }
    return 'on';
  }
  return 'off';
}

function hasSubmenuOptions(item: ModelItem): boolean {
  return (
    supportsThinkingControl(item) ||
    item.caps.supports_fast ||
    item.caps.context_presets.length > 1
  );
}

function buildItems(
  config: AppConfig,
  backendCapsMap: Record<string, ModelCapabilities>,
): Map<string, ModelItem[]> {
  const map = new Map<string, ModelItem[]>();
  Object.entries(config.providers).forEach(([providerKey, provider]) => {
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

interface EffortChoice {
  value: string;
  label: string;
  thinking_enabled: boolean;
  reasoning_effort: string | null;
}

function ModelSubmenu({
  item,
  onPatch,
  onCloseSubmenu,
  submenuRef,
}: {
  item: ModelItem;
  onPatch: (
    patch: {
      thinking_enabled?: boolean;
      reasoning_effort?: string | null;
      max_context_tokens?: number;
    },
    closeMenu: boolean,
  ) => void;
  onCloseSubmenu: () => void;
  submenuRef: React.RefObject<HTMLDivElement | null>;
}) {
  const { t } = useTranslation();
  const { caps, contextTokens } = item;
  const levels = getEffectiveEffortLevels(item);
  const showThinking = supportsThinkingControl(item);
  const showContext = caps.context_presets.length > 1;
  const activeEffort = resolveActiveEffortValue(item);

  const effortChoices = useMemo<EffortChoice[]>(() => {
    if (!showThinking) return [];
    const out: EffortChoice[] = [];
    if (!caps.always_thinking) {
      out.push({
        value: 'off',
        label: t('chat.modelSelector.effortLevels.off', { defaultValue: 'Off' }),
        thinking_enabled: false,
        reasoning_effort: null,
      });
    }
    if (levels.length > 0) {
      for (const level of levels) {
        const key = level.toLowerCase();
        out.push({
          value: key,
          label: t(`chat.modelSelector.effortLevels.${key}`, {
            defaultValue: formatEffortLabel(level),
          }),
          thinking_enabled: true,
          reasoning_effort: key,
        });
      }
    } else {
      out.push({
        value: 'on',
        label: t('chat.modelSelector.effortLevels.on', { defaultValue: 'On' }),
        thinking_enabled: true,
        reasoning_effort: null,
      });
    }
    return out;
  }, [caps.always_thinking, levels, showThinking, t]);

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (e.key === 'ArrowLeft' || e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onCloseSubmenu();
        return;
      }
      const choices = Array.from(
        submenuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? [],
      );
      if (choices.length === 0) return;
      const idx = choices.findIndex((el) => el === document.activeElement);
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        choices[(idx + 1) % choices.length]?.focus({ preventScroll: true });
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        choices[(idx - 1 + choices.length) % choices.length]?.focus({ preventScroll: true });
      } else if (e.key === 'Home') {
        e.preventDefault();
        choices[0]?.focus({ preventScroll: true });
      } else if (e.key === 'End') {
        e.preventDefault();
        choices[choices.length - 1]?.focus({ preventScroll: true });
      }
    },
    [onCloseSubmenu, submenuRef],
  );

  if (effortChoices.length === 0 && !showContext) {
    return null;
  }

  return (
    <div
      ref={submenuRef}
      className="model-submenu"
      role="menu"
      aria-label={t('chat.modelSelector.thinkingEffort', { defaultValue: 'Thinking effort' })}
      onClick={(e) => e.stopPropagation()}
      onKeyDown={handleKeyDown}
    >
      {effortChoices.length > 0 && (
        <div className="model-submenu-section">
          <div className="model-submenu-header">
            <span className="model-submenu-title">
              {t('chat.modelSelector.thinkingEffort', { defaultValue: 'Thinking effort' })}
            </span>
          </div>
          {effortChoices.map((choice) => {
            const selected = activeEffort === choice.value;
            return (
              <button
                key={choice.value}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                className={`model-submenu-choice${selected ? ' selected' : ''}`}
                onClick={() =>
                  onPatch(
                    {
                      thinking_enabled: choice.thinking_enabled,
                      reasoning_effort: choice.reasoning_effort,
                    },
                    true,
                  )
                }
              >
                <span className="model-submenu-choice-label">{choice.label}</span>
                {selected && <CheckIcon size={14} className="model-submenu-check" />}
              </button>
            );
          })}
        </div>
      )}

      {showContext && (
        <div className="model-submenu-section">
          <div className="model-submenu-header">
            <span className="model-submenu-title">
              {t('chat.modelSelector.context', { defaultValue: 'Context' })}
            </span>
          </div>
          {caps.context_presets.map((preset) => {
            const selected = contextTokens === preset;
            return (
              <button
                key={preset}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                className={`model-submenu-choice${selected ? ' selected' : ''}`}
                onClick={() => onPatch({ max_context_tokens: preset }, true)}
              >
                <span className="model-submenu-choice-label">{formatContextLabel(preset)}</span>
                {selected && <CheckIcon size={14} className="model-submenu-check" />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

export const ModelSelector = memo(function ModelSelector({
  currentModel,
}: {
  currentModel: string;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const configFromStore = useSelector((state: RootState) => state.settings.config);
  const backendCapsMap = useSelector((state: RootState) => state.settings.modelCapabilities);
  const [open, setOpen] = useState(false);
  const [search, setSearch] = useState('');
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [submenuOffsetBottom, setSubmenuOffsetBottom] = useState<number>(0);

  const dropdownRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const submenuRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const hoverTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const triggerId = useId();
  const menuId = useId();

  const effortLabel = useCallback(
    (level: string) =>
      t(`chat.modelSelector.effortLevels.${level.toLowerCase()}`, {
        defaultValue: formatEffortLabel(level),
      }),
    [t],
  );

  const groupedModels = useMemo(() => {
    if (!configFromStore) return new Map<string, ModelItem[]>();
    return buildItems(configFromStore, backendCapsMap);
  }, [backendCapsMap, configFromStore]);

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

  const currentKey = currentModel || configFromStore?.default_model || '';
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

  const closeMenu = useCallback((restoreFocus = false) => {
    setOpen(false);
    setSearch('');
    setHoveredKey(null);
    if (hoverTimer.current) {
      clearTimeout(hoverTimer.current);
      hoverTimer.current = null;
    }
    if (restoreFocus) {
      triggerRef.current?.focus({ preventScroll: true });
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    const handleOutsideClick = (e: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(e.target as Node)) {
        closeMenu(false);
      }
    };
    const handleOutsideFocus = (e: FocusEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(e.target as Node)) {
        closeMenu(false);
      }
    };
    document.addEventListener('mousedown', handleOutsideClick);
    document.addEventListener('focusin', handleOutsideFocus);
    return () => {
      document.removeEventListener('mousedown', handleOutsideClick);
      document.removeEventListener('focusin', handleOutsideFocus);
    };
  }, [closeMenu, open]);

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
  }, []);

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
  }, [alignFlyoutToRow, currentItem]);

  const handleSelect = useCallback(
    (key: string) => {
      closeMenu(true);
      if (configFromStore) {
        dispatch(switchModel({ modelKey: key, currentConfig: configFromStore }));
      }
    },
    [closeMenu, configFromStore, dispatch],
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
    (
      modelKey: string,
      patch: {
        thinking_enabled?: boolean;
        reasoning_effort?: string | null;
        max_context_tokens?: number;
      },
      shouldClose: boolean,
    ) => {
      if (!configFromStore) return;
      const parsed = parseModelKey(modelKey);
      if (!parsed) return;
      dispatch(
        updateModelSettings({
          modelKey,
          patch,
          currentConfig: configFromStore,
          alsoSwitch: modelKey !== configFromStore.default_model,
        }),
      );
      if (shouldClose) {
        closeMenu(true);
      }
    },
    [closeMenu, configFromStore, dispatch],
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
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeMenu(true);
        return;
      }
      if (e.key === 'Tab') {
        closeMenu(false);
        return;
      }
      if (document.activeElement === searchInputRef.current) {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          listRef.current?.querySelector<HTMLButtonElement>('.model-dropdown-item')?.focus({
            preventScroll: true,
          });
        }
        return;
      }
      const items = Array.from(
        listRef.current?.querySelectorAll<HTMLButtonElement>('.model-dropdown-item') ?? [],
      );
      if (items.length === 0) return;
      const idx = items.findIndex((el) => el === document.activeElement);
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        items[(idx + 1) % items.length]?.focus({ preventScroll: true });
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        items[(idx - 1 + items.length) % items.length]?.focus({ preventScroll: true });
      } else if (e.key === 'Home') {
        e.preventDefault();
        items[0]?.focus({ preventScroll: true });
      } else if (e.key === 'End') {
        e.preventDefault();
        items[items.length - 1]?.focus({ preventScroll: true });
      } else if (e.key === 'ArrowRight' && idx >= 0) {
        const key = items[idx].dataset.modelKey;
        if (key) {
          const item = flatItems.find((m) => m.key === key);
          if (item && hasSubmenuOptions(item)) {
            e.preventDefault();
            setHoveredKey(key);
            alignFlyoutToRow(items[idx]);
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
      }
    },
    [alignFlyoutToRow, closeMenu, flatItems],
  );

  const handleCloseSubmenuToRow = useCallback(() => {
    const key = hoveredKey;
    setHoveredKey(null);
    if (key) {
      findModelRowByKey(listRef.current, key)?.focus({ preventScroll: true });
    }
  }, [hoveredKey]);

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
                onPatch={(patch, shouldClose) => handlePatch(hoveredItem.key, patch, shouldClose)}
              />
            </div>
          )}
        </div>
      )}
    </div>
  );
});
