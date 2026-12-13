import { memo, useState, useCallback, useRef, useEffect, useMemo, useId } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import BrainIcon from 'lucide-react/dist/esm/icons/brain.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { updateModelSettings } from '../../features/settings/settingsSlice';
import {
  FALLBACK_EFFORT_LEVELS,
  effectiveContextTokens,
  formatContextLabel,
  formatEffortLabel,
  resolveEffectiveCapabilities,
} from '../../utils/modelCapabilities';

interface ThinkingOption {
  value: string; // 'off' | 'on' | 'low' | 'medium' | 'high' | 'xhigh' | 'max'
  label: string;
  description: string;
  thinking_enabled: boolean;
  reasoning_effort: string | null;
}

function parseModelKey(key: string): { providerKey: string; entryKey: string } | null {
  const slash = key.indexOf('/');
  if (slash < 0) return null;
  return { providerKey: key.slice(0, slash), entryKey: key.slice(slash + 1) };
}

export const ThinkingLevelSelector = memo(function ThinkingLevelSelector({
  currentModel,
}: {
  currentModel: string;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const backendCapsMap = useSelector((state: RootState) => state.settings.modelCapabilities);

  const [open, setOpen] = useState(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const openedByKeyboardRef = useRef(false);
  const triggerId = useId();

  const currentKey = currentModel || config?.default_model || '';

  const resolved = useMemo(() => {
    if (!config || !currentKey) return null;
    const parsed = parseModelKey(currentKey);
    if (!parsed) return null;
    const provider = config.providers[parsed.providerKey];
    const entry = provider?.models[parsed.entryKey];
    if (!provider || !entry) return null;

    const caps = resolveEffectiveCapabilities(
      entry.model_id,
      entry,
      backendCapsMap[currentKey] ?? null,
    );
    const contextTokens = effectiveContextTokens(
      entry.model_id,
      entry.max_context_tokens,
      provider.max_context_tokens,
    );
    return { provider, entry, caps, contextTokens };
  }, [backendCapsMap, config, currentKey]);

  const options = useMemo<ThinkingOption[]>(() => {
    if (!resolved) return [];
    const { caps } = resolved;

    const levels =
      caps.effort_levels.length > 0
        ? caps.effort_levels
        : !caps.known
          ? FALLBACK_EFFORT_LEVELS
          : [];

    const result: ThinkingOption[] = [];

    if (!caps.always_thinking) {
      result.push({
        value: 'off',
        label: t('chat.modelSelector.effortLevels.off', { defaultValue: 'Off' }),
        description: t('chat.modelSelector.effortDescriptions.off', {
          defaultValue: 'Fastest response, no reasoning tokens',
        }),
        thinking_enabled: false,
        reasoning_effort: null,
      });
    }

    if (levels.length > 0) {
      for (const level of levels) {
        const key = level.toLowerCase();
        result.push({
          value: key,
          label: t(`chat.modelSelector.effortLevels.${key}`, {
            defaultValue: formatEffortLabel(level),
          }),
          description: t(`chat.modelSelector.effortDescriptions.${key}`, {
            defaultValue: '',
          }),
          thinking_enabled: true,
          reasoning_effort: key,
        });
      }
    } else if (caps.supports_thinking) {
      result.push({
        value: 'on',
        label: t('chat.modelSelector.effortLevels.on', { defaultValue: 'On' }),
        description: t('chat.modelSelector.effortDescriptions.on', {
          defaultValue: 'Enable model reasoning',
        }),
        thinking_enabled: true,
        reasoning_effort: null,
      });
    }

    return result;
  }, [resolved, t]);

  // Show for thinking-capable models, models with thinking/effort configured,
  // and unknown/custom models so the user is never locked out of tuning thinking.
  const shouldRender = useMemo(() => {
    if (!resolved || options.length === 0) return false;
    const { caps, entry } = resolved;
    if (caps.supports_thinking || entry.thinking_enabled || Boolean(entry.reasoning_effort)) {
      return true;
    }
    return !caps.known;
  }, [options.length, resolved]);

  const activeValue = useMemo(() => {
    if (!resolved) return 'off';
    const { entry, caps } = resolved;
    const effort = entry.reasoning_effort?.trim().toLowerCase();
    if (effort && effort !== 'off') {
      return effort;
    }
    if (entry.thinking_enabled) {
      if (caps.effort_levels.length > 0) {
        if (caps.effort_levels.includes('medium')) return 'medium';
        return caps.effort_levels[0].toLowerCase();
      }
      return 'on';
    }
    if (caps.always_thinking) {
      if (caps.effort_levels.includes('medium')) return 'medium';
      return caps.effort_levels[0]?.toLowerCase() ?? 'on';
    }
    return 'off';
  }, [resolved]);

  const activeOption = useMemo(
    () => options.find((opt) => opt.value === activeValue) ?? options[0] ?? null,
    [activeValue, options],
  );

  const isThinkingActive = activeValue !== 'off';

  useEffect(() => {
    if (!open) return;
    const handleOutsideClick = (e: MouseEvent) => {
      if (wrapperRef.current && !wrapperRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const handleOutsideFocus = (e: FocusEvent) => {
      if (wrapperRef.current && !wrapperRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', handleOutsideClick);
    document.addEventListener('focusin', handleOutsideFocus);
    return () => {
      document.removeEventListener('mousedown', handleOutsideClick);
      document.removeEventListener('focusin', handleOutsideFocus);
    };
  }, [open]);

  // Focus first/checked item only when opened from keyboard.
  useEffect(() => {
    if (!open) return;
    if (!openedByKeyboardRef.current) return;
    openedByKeyboardRef.current = false;
    requestAnimationFrame(() => {
      const checked = menuRef.current?.querySelector<HTMLButtonElement>(
        '[role="menuitemradio"][aria-checked="true"]',
      );
      const first = menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"]');
      (checked ?? first)?.focus({ preventScroll: true });
    });
  }, [open]);

  const handleSelect = useCallback(
    (option: ThinkingOption) => {
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
      if (!config || !currentKey) return;
      dispatch(
        updateModelSettings({
          modelKey: currentKey,
          patch: {
            thinking_enabled: option.thinking_enabled,
            reasoning_effort: option.reasoning_effort,
          },
          currentConfig: config,
          alsoSwitch: false,
        }),
      );
    },
    [config, currentKey, dispatch],
  );

  const handleTriggerKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        openedByKeyboardRef.current = true;
        setOpen(true);
      } else if (e.key === 'Enter' || e.key === ' ') {
        openedByKeyboardRef.current = !open;
      } else if (e.key === 'Escape' && open) {
        e.preventDefault();
        setOpen(false);
      }
    },
    [open],
  );

  const handleMenuKeyDown = useCallback((e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
      return;
    }
    if (e.key === 'Tab') {
      setOpen(false);
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const items = Array.from(
      menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]:not(:disabled)') ??
        [],
    );
    if (items.length === 0) return;
    const currentIdx = items.indexOf(document.activeElement as HTMLButtonElement);
    let nextIdx = 0;
    if (e.key === 'Home') {
      nextIdx = 0;
    } else if (e.key === 'End') {
      nextIdx = items.length - 1;
    } else if (e.key === 'ArrowDown') {
      nextIdx = currentIdx < 0 ? 0 : (currentIdx + 1) % items.length;
    } else if (e.key === 'ArrowUp') {
      nextIdx = currentIdx <= 0 ? items.length - 1 : currentIdx - 1;
    }
    e.preventDefault();
    items[nextIdx]?.focus({ preventScroll: true });
  }, []);

  if (!shouldRender || !resolved || !activeOption) {
    return null;
  }

  return (
    <div className="thinking-selector-wrapper" ref={wrapperRef}>
      <button
        ref={triggerRef}
        id={triggerId}
        type="button"
        className={`thinking-selector-trigger${isThinkingActive ? ' is-active' : ''}${open ? ' is-open' : ''}`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={`${t('chat.modelSelector.thinkingLevel', { defaultValue: 'Thinking Level' })}: ${activeOption.label}`}
        onClick={() => setOpen((prev) => !prev)}
        onKeyDown={handleTriggerKeyDown}
      >
        <BrainIcon size={13} className="thinking-selector-icon" aria-hidden="true" />
        <span className="thinking-selector-label">{activeOption.label}</span>
        <ChevronDownIcon
          size={10}
          className={`thinking-selector-chevron${open ? ' open' : ''}`}
          aria-hidden="true"
        />
      </button>

      {open && (
        <div
          ref={menuRef}
          className="thinking-menu"
          role="menu"
          aria-labelledby={triggerId}
          onKeyDown={handleMenuKeyDown}
        >
          <div className="thinking-menu-header">
            <span className="thinking-menu-title">
              {t('chat.modelSelector.thinkingLevel', { defaultValue: 'Thinking Level' })}
            </span>
            <span className="thinking-menu-meta">
              {resolved.caps.always_thinking
                ? t('chat.modelSelector.thinkingAlwaysOn', { defaultValue: 'Always on' })
                : `${formatContextLabel(resolved.contextTokens)} ctx`}
            </span>
          </div>

          <div
            role="group"
            aria-label={t('chat.modelSelector.thinkingLevel', { defaultValue: 'Thinking Level' })}
          >
            {options.map((opt) => {
              const checked = opt.value === activeValue;
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="menuitemradio"
                  aria-checked={checked}
                  className={`thinking-menu-item${checked ? ' is-selected' : ''}`}
                  onClick={() => handleSelect(opt)}
                >
                  <span className="thinking-menu-item-body">
                    <span className="thinking-menu-item-label">{opt.label}</span>
                    {opt.description && (
                      <span className="thinking-menu-item-desc">{opt.description}</span>
                    )}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
});
