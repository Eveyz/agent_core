import { memo, useCallback, useId, useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import type { ProviderModelEntry } from '../../features/settings/settingsSlice';
import {
  FALLBACK_EFFORT_LEVELS,
  formatContextLabel,
  formatEffortLabel,
  type ModelCapabilities,
} from '../../utils/modelCapabilities';

export type BrandFamily =
  | 'google'
  | 'anthropic'
  | 'openai'
  | 'deepseek'
  | 'nvidia'
  | 'qwen'
  | 'meta'
  | 'local'
  | 'generic';

export interface ModelItem {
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

export interface ModelPatch {
  thinking_enabled?: boolean;
  reasoning_effort?: string | null;
  max_context_tokens?: number;
}

export function detectBrand(providerKey: string, modelId: string, baseUrl: string): BrandFamily {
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

export const ModelGlyph = memo(function ModelGlyph({ brand }: { brand: BrandFamily }) {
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
});

export function getEffectiveEffortLevels(item: ModelItem): string[] {
  if (item.caps.effort_levels.length > 0) return item.caps.effort_levels;
  if (!item.caps.known) return FALLBACK_EFFORT_LEVELS;
  return [];
}

export function supportsThinkingControl(item: ModelItem): boolean {
  return (
    item.caps.supports_thinking ||
    !item.caps.known ||
    item.caps.effort_levels.length > 0 ||
    Boolean(item.entry.thinking_enabled) ||
    Boolean(item.entry.reasoning_effort)
  );
}

export function resolveActiveEffortValue(item: ModelItem): string | null {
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

export function hasSubmenuOptions(item: ModelItem): boolean {
  return (
    supportsThinkingControl(item) ||
    item.caps.supports_fast ||
    item.caps.context_presets.length > 1
  );
}

interface EffortChoice {
  value: string;
  label: string;
  thinking_enabled: boolean;
  reasoning_effort: string | null;
}

export const ModelSubmenu = memo(function ModelSubmenu({
  item,
  onPatch,
  onCloseSubmenu,
  submenuRef,
}: {
  item: ModelItem;
  onPatch: (modelKey: string, patch: ModelPatch, closeMenu: boolean) => void;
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
                    item.key,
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
                onClick={() => onPatch(item.key, { max_context_tokens: preset }, true)}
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
});
